use super::*;
use futures::future::try_join_all;
use inference::{DIGEST, SELECT, SOURCE};

#[derive(Deserialize)]
struct Inventory {
    paths: Vec<String>,
    sizes: Vec<u64>,
    fingerprint: String,
    read_binding: String,
    list_binding: String,
}
impl Inventory {
    fn snapshot(&self, p: &Plan) -> Result<Snapshot> {
        if self.paths.is_empty()
            || self.paths.len() != self.sizes.len()
            || self.fingerprint.is_empty()
            || self.paths.windows(2).any(|v| v[0] >= v[1])
            || self.read_binding != p.read
            || self.list_binding != p.list
        {
            return Err("Empty, unordered or unauthorized repository inventory".into());
        }
        let mut groups = BTreeMap::new();
        for path in &self.paths {
            let root = path.split_once('/').map_or(".", |(k, _)| k);
            *groups.entry(root.to_owned()).or_default() += 1;
        }
        Ok(Snapshot {
            fingerprint: self.fingerprint.clone(),
            count: self.paths.len(),
            groups,
            bytes: self
                .sizes
                .iter()
                .try_fold(0u64, |s, n| s.checked_add(*n))
                .ok_or("Invalid inventory size")?,
        })
    }
}
impl Runtime {
    pub(super) fn permitted_review(&self, c: &Caller, j: &Job) -> bool {
        j.expires() > now()
            && self.ports.authorized(c, "llm.bot.generate")
            && self.ports.authorized(c, "tools.invoke.bot_workspace")
    }

    async fn inventory(&self, c: &Caller, j: &Job) -> Result<Inventory> {
        if !self.permitted_review(c, j) {
            return Err("Workspace or model grant expired".into());
        }
        let v = self
            .ports
            .request(
                c,
                "tools.inventory",
                json!({"workspace":j.config.workspace}),
            )
            .await?;
        serde_json::from_value(v).map_err(|_| "Missing repository inventory".into())
    }

    pub(super) async fn start_inference(&self, c: &Caller, j: &Job, count: usize) -> Result<()> {
        let _lease = j.lock_lease().await;
        self.store
            .update_guarded(&c.owner, None, None, Some(j.expires()), |a| {
                if !self.permitted_review(c, j) || !a.valid(j) {
                    return Err("Grant revoked".into());
                }
                let active = a
                    .jobs
                    .get_mut(&j.task.task_id)
                    .filter(|v| v.holds(j) && !v.inference_started)
                    .ok_or("stale lease")?;
                active.inference_started = true;
                active
                    .audit
                    .push(json!({"action":"review_dispatch","count":count,"at":now()}));
                Ok(())
            })
            .await
    }

    pub(crate) async fn review_repository(&self, c: &Caller, j: &Job) -> Result<Value> {
        let p = j.context.repository.as_ref().ok_or("Review plan missing")?;
        let inventory = self.inventory(c, j).await?;
        let snapshot = inventory.snapshot(p)?;
        let step = if p.snapshot.is_none()
            || p.revision != j.context.revision
            || p.notes.iter().any(|n| n.citations.is_empty())
        {
            Step::Inventory(snapshot)
        } else {
            if p.snapshot.as_ref() != Some(&snapshot) {
                return Err(
                    "Workspace changed during repository review. Results are incomplete.".into(),
                );
            }
            let model = self
                .ports
                .metering_binding(c, &j.config.provider, &j.config.model)
                .await?;
            j.context.verify_binding(&model)?;
            if let Some((start, count, request)) = reduce(j, p, &model)? {
                self.start_inference(c, j, 1).await?;
                Step::Reduce {
                    start,
                    count,
                    verdict: self
                        .verdict(c, j, request, references(&p.notes[start..start + count]))
                        .await?,
                }
            } else if p.complete() {
                let action = self.recheck(c, j, p, &model, &inventory.paths).await?;
                if matches!(action, Step::Accept(_))
                    && self.inventory(c, j).await?.snapshot(p)? != snapshot
                {
                    return Err("Workspace changed before acceptance. No complete result.".into());
                }
                action
            } else {
                self.review_batch(c, j, p, &inventory, &model).await?
            }
        };
        serde_json::to_value(step).map_err(|_| "Invalid repository checkpoint".into())
    }

    async fn review_batch(
        &self,
        c: &Caller,
        j: &Job,
        p: &Plan,
        inventory: &Inventory,
        model: &MeteringBinding,
    ) -> Result<Step> {
        let (meter, budget) = inference::source_budget(j, model)?;
        let parallel = (j.config.concurrency as usize).clamp(1, 4);
        let mut end = p.cursor.file;
        let mut bytes = 0;
        while end < inventory.paths.len()
            && bytes < budget * parallel * 3
            && end - p.cursor.file < 128
        {
            bytes += inventory.sizes[end] as usize;
            end += 1;
        }
        let mut sources = Vec::new();
        for paths in inventory.paths[p.cursor.file..end].chunks(parallel) {
            let reads = paths
                .iter()
                .map(|path| self.read_source(c, j, path, &p.read))
                .collect::<Vec<_>>();
            sources.extend(try_join_all(reads).await?);
        }
        let cursor = p.cursor.clone();
        let (packets, sources) = tokio::task::spawn_blocking(move || {
            packing::pack(&cursor, &sources, &meter, budget, parallel)
                .map(|packets| (packets, sources))
        })
        .await
        .map_err(|_| "Review packing unavailable")??;
        let count = packets
            .iter()
            .filter(|packet| p.cached(packet).is_none())
            .count();
        self.start_inference(c, j, count).await?;
        let work = packets
            .into_iter()
            .map(|packet| self.inspect_packet(c, j, p, model, &sources, packet));
        let mut batches = Vec::new();
        let mut failed = None;
        for result in futures::future::join_all(work).await {
            match result {
                Ok(parts) => batches.extend(parts),
                Err(e) => {
                    failed.get_or_insert(e);
                }
            }
        }
        if let Some(error) = failed {
            return Ok(Step::Interrupted(batches, error));
        }
        Ok(Step::Review(batches))
    }
    async fn inspect_packet(
        &self,
        c: &Caller,
        j: &Job,
        p: &Plan,
        model: &MeteringBinding,
        sources: &[reading::Source],
        packet: packing::Packet,
    ) -> Result<Vec<Batch>> {
        let mut work = vec![(packet, 0)];
        let mut ready = vec![];
        while let Some((packet, depth)) = work.pop() {
            if let Some(old) = p.cached(&packet) {
                ready.push(Batch {
                    proof: packet.proof,
                    end: packet.end,
                    verdict: old.verdict.clone(),
                });
                continue;
            }
            let request = inference::prompt(j, model, SOURCE, &packet.body)?;
            match self
                .verdict(c, j, request, source_names(&packet.proof))
                .await
            {
                Ok(verdict) => ready.push(Batch {
                    end: packet.end,
                    proof: packet.proof,
                    verdict,
                }),
                Err(e) if depth < 3 && packet.rows.len() > 1 && inference::repairable(&e) => {
                    self.authorize_recovery(c, j, "SUBDIVIDE_REVIEW", depth + 1)
                        .await?;
                    let [left, right] = packing::halves(&p.cursor, sources, packet.rows)?;
                    work.push((right, depth + 1));
                    work.push((left, depth + 1));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(ready)
    }
}

impl Plan {
    fn cached(&self, packet: &packing::Packet) -> Option<&Batch> {
        self.pending
            .iter()
            .find(|b| b.covers(&packet.end, &packet.proof))
    }
}

pub(super) fn report(p: &Plan) -> String {
    json!({"files":p.cursor.file,"lines":p.lines,"batches":p.batches,"groups":p.snapshot.as_ref().map(|v|&v.groups),
        "all_source_ranges_reviewed":p.complete(),"reports":p.notes.iter().map(|n|&n.text).collect::<Vec<_>>()}).to_string()
}

// Compact only verified summaries. The complete set of individual reviews
// remains in the scoped journal. Never drop reviews to make the prompt fit.
fn reduce(j: &Job, p: &Plan, m: &MeteringBinding) -> Result<Option<(usize, usize, Value)>> {
    let target = 16;
    if p.notes.len() < target && !p.complete() {
        return Ok(None);
    }
    let mut start = p.notes.len();
    while start > 0 {
        let level = p.notes[start - 1].level;
        let stop = start;
        while start > 0 && p.notes[start - 1].level == level {
            start -= 1
        }
        if stop - start >= target {
            break;
        }
    }
    let mut count = target.min(p.notes.len() - start);
    if count < target
        || p.notes[start..start + count]
            .iter()
            .any(|n| n.level != p.notes[start].level)
    {
        if !p.complete() || inference::prompt(j, m, SELECT, &report(p)).is_ok() {
            return Ok(None);
        }
        start = 0;
        count = target.min(p.notes.len());
    }
    while count >= 2 {
        let text = json!(p.notes[start..start + count]
            .iter()
            .map(|n| &n.text)
            .collect::<Vec<_>>())
        .to_string();
        if let Ok(req) = inference::prompt(j, m, DIGEST, &text) {
            return Ok(Some((start, count, req)));
        }
        count /= 2;
    }
    Err(metering::OVERFLOW.into())
}
