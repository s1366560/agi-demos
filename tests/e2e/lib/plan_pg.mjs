import assert from 'node:assert/strict';
import {randomSecret} from './env.mjs';

export function pgFixture(env = process.env) {
  for (const name of ['TEST_DATABASE_URL','AGISTACK_MINIO_FIXTURE_ENDPOINT',
    'AGISTACK_MINIO_FIXTURE_ACCESS','AGISTACK_MINIO_FIXTURE_SECRET']) {
    assert.ok(env[name], 'Missing test fixture '+name);
  }
  const endpoint = new URL(env.AGISTACK_MINIO_FIXTURE_ENDPOINT);
  assert.ok(['127.0.0.1','localhost','[::1]'].includes(endpoint.hostname));
  return {
    DATABASE_URL:env.TEST_DATABASE_URL,
    AGISTACK_PG_PROJECT_ID:'plan-'+randomSecret(8),
    AGISTACK_S3_ENDPOINT:endpoint.origin,
    AGISTACK_S3_REGION:'us-east-1',
    AGISTACK_S3_FORCE_PATH_STYLE:'true',
    AGISTACK_S3_BUCKET:'plan-'+randomSecret(8),
    AGISTACK_S3_ENSURE_BUCKET:'true',
    AGISTACK_S3_ACCESS_KEY:env.AGISTACK_MINIO_FIXTURE_ACCESS,
    AGISTACK_S3_SECRET_KEY:env.AGISTACK_MINIO_FIXTURE_SECRET,
    // The fixture uses static MinIO credentials. startHost deletes undefined
    // overrides so no ambient AWS session is sent to the fixture endpoint.
    AGISTACK_S3_SESSION_TOKEN:undefined,
    S3_SESSION_TOKEN:undefined,
    AWS_SESSION_TOKEN:undefined,
  };
}
