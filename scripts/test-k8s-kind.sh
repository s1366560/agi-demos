#!/usr/bin/env bash
set -euo pipefail

# Opt-in real-cluster Kubernetes E2E verification on Kind.
#
# Exercises:
#   1. Disposable Kind cluster + local Docker image builds (host, operator, backup)
#   2. Thin Helm chart installation (HA 2 replicas + PDB + Lease leader election)
#   3. Dev backing services (PostgreSQL 16 + MinIO) + 2-replica AgiStackCluster
#   4. Stateless round-robin verification across both pods (SPA, /ready, /metrics,
#      cross-pod auth session & minted API key without sticky sessions)
#   5. Controlled upgrade with pre-upgrade backup + migrate Job + rolling rollout
#   6. Ad-hoc backup -> data mutation -> safe quiesced restore -> state & probe verification
#
# Environment overrides:
#   KIND_CLUSTER_NAME   Kind cluster name (default: agistack-e2e)
#   KEEP_CLUSTER=1      Preserve the Kind cluster on exit for manual debugging
#   SKIP_BUILD=1        Skip docker build and reuse existing local images

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CLUSTER_NAME="${KIND_CLUSTER_NAME:-agistack-e2e}"
OPERATOR_NS="agistack-system"
WORKLOAD_NS="agistack-dev"
HOST_IMAGE_V1="agistack-host:e2e-v1"
HOST_IMAGE_V2="agistack-host:e2e-v2"
OPERATOR_IMAGE="agistack-operator:e2e"
BACKUP_IMAGE="agistack-backup:e2e"

PORT_FORWARD_PIDS=()

log() {
  printf '[k8s-e2e] %s\n' "$*"
}

die() {
  printf '[k8s-e2e] ERROR: %s\n' "$*" >&2
  exit 1
}

require_cmd() {
  command -v "$1" >/dev/null 2>&1 || die "missing required command '$1' on PATH"
}

stop_port_forwards() {
  for pid in "${PORT_FORWARD_PIDS[@]:-}"; do
    if [[ -n "$pid" ]] && kill -0 "$pid" >/dev/null 2>&1; then
      kill "$pid" >/dev/null 2>&1 || true
      wait "$pid" >/dev/null 2>&1 || true
    fi
  done
  PORT_FORWARD_PIDS=()
}

cleanup() {
  stop_port_forwards
  if [[ "${KEEP_CLUSTER:-0}" != "1" ]]; then
    log "Deleting Kind cluster '${CLUSTER_NAME}'"
    kind delete cluster --name "${CLUSTER_NAME}" >/dev/null 2>&1 || true
  else
    log "KEEP_CLUSTER=1 set; leaving Kind cluster '${CLUSTER_NAME}' running"
  fi
}

trap cleanup EXIT

wait_for_jsonpath() {
  local ns="$1"
  local resource="$2"
  local jsonpath="$3"
  local expected="$4"
  local timeout_secs="${5:-300}"
  local elapsed=0
  local current=""
  while (( elapsed < timeout_secs )); do
    current="$(kubectl -n "$ns" get "$resource" -o "jsonpath=${jsonpath}" 2>/dev/null || true)"
    if [[ "$current" == "$expected" ]]; then
      return 0
    fi
    sleep 3
    elapsed=$((elapsed + 3))
  done
  kubectl -n "$ns" describe "$resource" >&2 || true
  die "timed out waiting for ${ns}/${resource} ${jsonpath} == '${expected}' (last='${current}')"
}

wait_for_http_ok() {
  local url="$1"
  local timeout_secs="${2:-30}"
  local elapsed=0
  while (( elapsed < timeout_secs )); do
    if curl -fsS "$url" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done
  die "timed out waiting for HTTP 200 from ${url}"
}

start_port_forward() {
  local ns="$1"
  local target="$2"
  local mapping="$3"
  kubectl -n "$ns" port-forward "$target" "$mapping" >/dev/null 2>&1 &
  PORT_FORWARD_PIDS+=("$!")
}

for cmd in docker kind helm kubectl curl jq; do
  require_cmd "$cmd"
done

log "Checking Helm chart before cluster boot"
node "${ROOT_DIR}/scripts/check-k8s-chart.mjs" --require-helm

if [[ "${SKIP_BUILD:-0}" != "1" ]]; then
  log "Building host, operator, and backup container images"
  docker build -t "${HOST_IMAGE_V1}" -f "${ROOT_DIR}/Dockerfile" "${ROOT_DIR}"
  docker tag "${HOST_IMAGE_V1}" "${HOST_IMAGE_V2}"
  docker build -t "${OPERATOR_IMAGE}" -f "${ROOT_DIR}/Dockerfile.operator" "${ROOT_DIR}"
  docker build -t "${BACKUP_IMAGE}" -f "${ROOT_DIR}/Dockerfile.backup" "${ROOT_DIR}"
fi

log "Creating disposable Kind cluster '${CLUSTER_NAME}'"
kind delete cluster --name "${CLUSTER_NAME}" >/dev/null 2>&1 || true
kind create cluster --name "${CLUSTER_NAME}" --wait 120s

log "Loading local images into Kind"
for img in "${HOST_IMAGE_V1}" "${HOST_IMAGE_V2}" "${OPERATOR_IMAGE}" "${BACKUP_IMAGE}"; do
  kind load docker-image "$img" --name "${CLUSTER_NAME}"
done

log "Installing agistack-operator Helm chart (HA 2 replicas + PDB)"
helm upgrade --install agistack-operator "${ROOT_DIR}/charts/agistack-operator" \
  --namespace "${OPERATOR_NS}" \
  --create-namespace \
  --set replicaCount=2 \
  --set pdb.enabled=true \
  --set image.repository="agistack-operator" \
  --set image.tag="e2e" \
  --set image.pullPolicy="IfNotPresent" \
  --set defaultBackupToolsImage="${BACKUP_IMAGE}"

log "Waiting for HA operator rollout (2 replicas) and verifying /readyz + /leaderz + /metrics"
kubectl -n "${OPERATOR_NS}" rollout status deployment/agistack-operator --timeout=120s
read -r -a OP_PODS <<< "$(kubectl -n "${OPERATOR_NS}" get pods -l app.kubernetes.io/name=agistack-operator,app.kubernetes.io/component=operator -o jsonpath='{.items[*].metadata.name}')"
[[ "${#OP_PODS[@]}" -eq 2 ]] || die "expected 2 operator pods, found ${#OP_PODS[@]}"

for idx in 0 1; do
  local_port=$((18081 + idx))
  start_port_forward "${OPERATOR_NS}" "pod/${OP_PODS[$idx]}" "${local_port}:8081"
  wait_for_http_ok "http://127.0.0.1:${local_port}/readyz" 30
done

LEADER_COUNT=0
STANDBY_COUNT=0
ELECTION_ELAPSED=0
ELECTION_TIMEOUT=30
LAST_ELECTION_ERR=""
while (( ELECTION_ELAPSED < ELECTION_TIMEOUT )); do
  LEADER_COUNT=0
  STANDBY_COUNT=0
  LAST_ELECTION_ERR=""
  for idx in 0 1; do
    local_port=$((18081 + idx))
    leader_status="$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${local_port}/leaderz" || true)"
    metrics_body="$(curl -fsS "http://127.0.0.1:${local_port}/metrics" 2>/dev/null || true)"
    if [[ "${leader_status}" == "200" ]]; then
      if printf '%s\n' "${metrics_body}" | grep -q "agistack_operator_leader 1"; then
        LEADER_COUNT=$((LEADER_COUNT + 1))
      else
        LAST_ELECTION_ERR="leader pod ${OP_PODS[$idx]} returned 200 on /leaderz without agistack_operator_leader 1"
      fi
    elif [[ "${leader_status}" == "503" ]]; then
      if printf '%s\n' "${metrics_body}" | grep -q "agistack_operator_leader 0"; then
        STANDBY_COUNT=$((STANDBY_COUNT + 1))
      else
        LAST_ELECTION_ERR="standby pod ${OP_PODS[$idx]} returned 503 on /leaderz without agistack_operator_leader 0"
      fi
    else
      LAST_ELECTION_ERR="unexpected HTTP ${leader_status} from /leaderz on ${OP_PODS[$idx]}"
    fi
  done
  if [[ "${LEADER_COUNT}" -eq 1 && "${STANDBY_COUNT}" -eq 1 && -z "${LAST_ELECTION_ERR}" ]]; then
    break
  fi
  sleep 2
  ELECTION_ELAPSED=$((ELECTION_ELAPSED + 2))
done
stop_port_forwards
[[ "${LEADER_COUNT}" -eq 1 && "${STANDBY_COUNT}" -eq 1 && -z "${LAST_ELECTION_ERR}" ]] \
  || die "expected 1 leader and 1 standby operator replica after ${ELECTION_TIMEOUT}s, got leaders=${LEADER_COUNT} standbys=${STANDBY_COUNT}${LAST_ELECTION_ERR:+ (${LAST_ELECTION_ERR})}"

log "Deploying dev backing services (PostgreSQL 16 + MinIO) into '${WORKLOAD_NS}'"
kubectl create namespace "${WORKLOAD_NS}" --dry-run=client -o yaml | kubectl apply -f -
kubectl -n "${WORKLOAD_NS}" apply -f "${ROOT_DIR}/deploy/examples/dev-backing-services.yaml"
kubectl -n "${WORKLOAD_NS}" rollout status deployment/agistack-dev-postgres --timeout=120s
kubectl -n "${WORKLOAD_NS}" rollout status deployment/agistack-dev-minio --timeout=120s
kubectl -n "${WORKLOAD_NS}" wait --for=condition=complete job/agistack-dev-minio-init --timeout=120s

log "Deploying 2-replica AgiStackCluster using local e2e-v1 image"
sed \
  -e 's|repository: ghcr.io/s1366560/agistack-host|repository: agistack-host|' \
  -e 's|tag: "0.2.0"|tag: "e2e-v1"|' \
  -e 's|toolsImage: ghcr.io/s1366560/agistack-backup:0.2.0|toolsImage: agistack-backup:e2e|' \
  "${ROOT_DIR}/deploy/examples/cluster-dev.yaml" \
  | kubectl -n "${WORKLOAD_NS}" apply -f -

wait_for_jsonpath "${WORKLOAD_NS}" agistackcluster/agistack-dev '{.status.phase}' 'Ready' 300
wait_for_jsonpath "${WORKLOAD_NS}" agistackcluster/agistack-dev '{.status.readyReplicas}' '2' 180

log "Verifying stateless multi-replica parity across both host pods"
read -r -a PODS <<< "$(kubectl -n "${WORKLOAD_NS}" get pods -l app.kubernetes.io/instance=agistack-dev,app.kubernetes.io/component=host -o jsonpath='{.items[*].metadata.name}')"
[[ "${#PODS[@]}" -ge 2 ]] || die "expected at least 2 host pods, found ${#PODS[@]}"

start_port_forward "${WORKLOAD_NS}" "pod/${PODS[0]}" 18001:8000
start_port_forward "${WORKLOAD_NS}" "pod/${PODS[1]}" 18002:8000
start_port_forward "${WORKLOAD_NS}" svc/agistack-dev 19090:9090
wait_for_http_ok "http://127.0.0.1:18001/ready" 30
wait_for_http_ok "http://127.0.0.1:18002/ready" 30
wait_for_http_ok "http://127.0.0.1:19090/metrics" 30

curl -fsS "http://127.0.0.1:18001/" >/dev/null
curl -fsS "http://127.0.0.1:18002/" >/dev/null
curl -fsS "http://127.0.0.1:19090/metrics" | grep -q "agistack_up 1" \
  || die "host /metrics did not report agistack_up 1"

LOGIN_RESP="$(curl -fsS -X POST "http://127.0.0.1:18001/api/v1/auth/login" \
  -H 'content-type: application/json' \
  -d '{"email":"admin@dev.local","password":"DevAdminPassword2026!"}')"
TOKEN="$(printf '%s' "${LOGIN_RESP}" | jq -r '.token')"
LOGIN_USER_ID="$(printf '%s' "${LOGIN_RESP}" | jq -r '.user_id')"
[[ -n "${TOKEN}" && "${TOKEN}" != "null" ]] || die "failed to log in on pod 0"
[[ -n "${LOGIN_USER_ID}" && "${LOGIN_USER_ID}" != "null" ]] || die "failed to capture user_id from login on pod 0"

ME_EMAIL="$(curl -fsS "http://127.0.0.1:18002/api/v1/auth/me" \
  -H "authorization: Bearer ${TOKEN}" \
  | jq -r '.email')"
[[ "${ME_EMAIL}" == "admin@dev.local" ]] || die "pod 1 did not verify pod 0 session token (got '${ME_EMAIL}')"

MINT_RESP="$(curl -fsS -X POST "http://127.0.0.1:18001/api/v1/auth/api-keys" \
  -H "authorization: Bearer ${TOKEN}" \
  -H 'content-type: application/json' \
  -d '{"label":"e2e-before-backup","role":"admin"}')"
API_KEY_ID="$(printf '%s' "${MINT_RESP}" | jq -r '.key_id')"
API_KEY_PLAINTEXT="$(printf '%s' "${MINT_RESP}" | jq -r '.plaintext_key')"
[[ -n "${API_KEY_ID}" && "${API_KEY_ID}" != "null" ]] || die "failed to mint API key on pod 0"

KEY_CHECK_RESP="$(curl -fsS "http://127.0.0.1:18002/api/v1/auth/me" \
  -H "x-api-key: ${API_KEY_PLAINTEXT}")"
KEY_CHECK_USER_ID="$(printf '%s' "${KEY_CHECK_RESP}" | jq -r '.user_id')"
KEY_CHECK_AUTH_METHOD="$(printf '%s' "${KEY_CHECK_RESP}" | jq -r '.auth_method')"
[[ "${KEY_CHECK_USER_ID}" == "${LOGIN_USER_ID}" && "${KEY_CHECK_AUTH_METHOD}" == "api_key" ]] \
  || die "pod 1 did not accept API key minted on pod 0 (got user_id='${KEY_CHECK_USER_ID}' auth_method='${KEY_CHECK_AUTH_METHOD}')"
stop_port_forwards

log "Running controlled upgrade (pre-upgrade backup + migrate Job + rollout to e2e-v2)"
kubectl -n "${WORKLOAD_NS}" patch agistackcluster agistack-dev --type=merge \
  -p '{"spec":{"upgrade":{"backupBeforeUpgrade":true},"image":{"tag":"e2e-v2"}}}'
wait_for_jsonpath "${WORKLOAD_NS}" agistackcluster/agistack-dev '{.status.currentImage}' "${HOST_IMAGE_V2}" 300
wait_for_jsonpath "${WORKLOAD_NS}" agistackcluster/agistack-dev '{.status.upgradePhase}' 'Idle' 120
wait_for_jsonpath "${WORKLOAD_NS}" agistackcluster/agistack-dev '{.status.phase}' 'Ready' 120

log "Creating ad-hoc AgiStackBackup before data mutation"
kubectl -n "${WORKLOAD_NS}" apply -f - <<'EOF'
apiVersion: agistack.io/v1alpha1
kind: AgiStackBackup
metadata:
  name: agistack-dev-e2e-backup
spec:
  clusterRef: agistack-dev
  includeS3Artifacts: true
  deleteRemoteOnDelete: false
  activeDeadlineSeconds: 600
EOF
wait_for_jsonpath "${WORKLOAD_NS}" agistackbackup/agistack-dev-e2e-backup '{.status.phase}' 'Succeeded' 300

log "Mutating state after backup (revoking API key)"
start_port_forward "${WORKLOAD_NS}" svc/agistack-dev 18000:8000
wait_for_http_ok "http://127.0.0.1:18000/ready" 30
curl -fsS -X DELETE "http://127.0.0.1:18000/api/v1/auth/api-keys/${API_KEY_ID}" \
  -H "authorization: Bearer ${TOKEN}" >/dev/null
POST_REVOKE_STATUS="$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:18000/api/v1/auth/me" \
  -H "x-api-key: ${API_KEY_PLAINTEXT}")"
[[ "${POST_REVOKE_STATUS}" == "401" ]] || die "expected 401 after API key revocation, got ${POST_REVOKE_STATUS}"
stop_port_forwards

log "Running quiesced AgiStackRestore from agistack-dev-e2e-backup"
kubectl -n "${WORKLOAD_NS}" apply -f - <<'EOF'
apiVersion: agistack.io/v1alpha1
kind: AgiStackRestore
metadata:
  name: agistack-dev-e2e-restore
spec:
  clusterRef: agistack-dev
  backupRef: agistack-dev-e2e-backup
  restoreS3Artifacts: true
  purgeS3PrefixBeforeRestore: false
  ignoreVaultKeyMismatch: false
  suspendClusterDuringRestore: true
  runPostRestoreMigration: true
  activeDeadlineSeconds: 600
EOF
wait_for_jsonpath "${WORKLOAD_NS}" agistackrestore/agistack-dev-e2e-restore '{.status.phase}' 'Succeeded' 300
wait_for_jsonpath "${WORKLOAD_NS}" agistackcluster/agistack-dev '{.status.phase}' 'Ready' 180
wait_for_jsonpath "${WORKLOAD_NS}" agistackcluster/agistack-dev '{.status.readyReplicas}' '2' 180

log "Verifying pre-mutation API key, /ready, and /metrics after restore"
start_port_forward "${WORKLOAD_NS}" svc/agistack-dev 18000:8000
start_port_forward "${WORKLOAD_NS}" svc/agistack-dev 19090:9090
wait_for_http_ok "http://127.0.0.1:18000/ready" 30
wait_for_http_ok "http://127.0.0.1:19090/metrics" 30

RESTORED_RESP="$(curl -fsS "http://127.0.0.1:18000/api/v1/auth/me" \
  -H "x-api-key: ${API_KEY_PLAINTEXT}")"
RESTORED_USER_ID="$(printf '%s' "${RESTORED_RESP}" | jq -r '.user_id')"
RESTORED_AUTH_METHOD="$(printf '%s' "${RESTORED_RESP}" | jq -r '.auth_method')"
[[ "${RESTORED_USER_ID}" == "${LOGIN_USER_ID}" && "${RESTORED_AUTH_METHOD}" == "api_key" ]] \
  || die "expected pre-mutation API key to work after restore (got user_id='${RESTORED_USER_ID}' auth_method='${RESTORED_AUTH_METHOD}')"
curl -fsS "http://127.0.0.1:19090/metrics" | grep -q "agistack_ready 1" \
  || die "host /metrics did not report agistack_ready 1 after restore"

log "Kind E2E verification PASSED"
