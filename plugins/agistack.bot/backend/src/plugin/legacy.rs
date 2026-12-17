//! v1 stored all users together. Only the platform administrator can review and
//! assign a record. The import itself runs under the assigned user's journal.
use super::*;
use sha2::{Digest, Sha256};

fn unavailable() -> String {
    "storage unavailable".into()
}

fn claim_key(id: &str) -> String {
    format!("legacy:bot:{:x}", Sha256::digest(id.as_bytes()))
}

fn fingerprint(row: &Value) -> String {
    format!("{:x}", Sha256::digest(row.to_string()))
}

pub(super) async fn handle(
    rt: &Runtime,
    ports: &Providers,
    req: &PluginHttpRequest,
) -> Result<PluginHttpResponse, String> {
    let p = &req.principal;
    let tenant = &p.tenant_id;
    let admin = p.is_platform_superadmin();
    let api = &ports.host;
    let _lock = ports.claims.lock().await;
    let state = api
        .storage_get(tenant, "bot_state:v1")
        .await
        .map_err(|_| unavailable())?
        .unwrap_or_else(|| json!({"bots":[]}));
    let bots = state["bots"].as_array().ok_or_else(unavailable)?;
    if req.method == "GET" {
        if admin && req.query_param("export") == Some("1") {
            return Ok(PluginHttpResponse::ok_json(&state));
        }
        let mut available = vec![];
        for bot in bots {
            let id = bot["id"].as_str().ok_or_else(unavailable)?;
            let assigned = api
                .storage_get(tenant, &claim_key(id))
                .await
                .map_err(|_| unavailable())?;
            if admin
                || assigned
                    .as_ref()
                    .is_some_and(|a| a["assignee"] == p.user_id && a["digest"] == fingerprint(bot))
            {
                available.push(json!({"id":id,"name":bot["name"],"digest":fingerprint(bot),"assignment":assigned}));
            }
        }
        return Ok(PluginHttpResponse::ok_json(&available));
    }
    let body: Value = req.json_body()?;
    let id = body["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("missing id")?;
    let key = claim_key(id);
    let existing = api
        .storage_get(tenant, &key)
        .await
        .map_err(|_| unavailable())?;
    let user = match body.get("assignee") {
        Some(value) if admin => value
            .as_str()
            .filter(|user| !user.trim().is_empty())
            .ok_or("missing assignee")?,
        None if existing
            .as_ref()
            .is_some_and(|a| a["assignee"] == p.user_id) =>
        {
            &p.user_id
        }
        _ => return Ok(failure_response("Bot access denied")),
    };
    let mut matches = bots.iter().filter(|row| row["id"] == id);
    let row = matches.next().ok_or("stale legacy assignment")?;
    let digest = fingerprint(row);
    let assignment = json!({"digest":digest,"assignee":user});
    if matches.next().is_some()
        || body["digest"] != digest
        || existing.as_ref().is_some_and(|a| *a != assignment)
    {
        return Ok(failure_response("stale legacy assignment"));
    }
    if existing.is_none() {
        api.storage_set(tenant, &key, assignment.clone())
            .await
            .map_err(|_| unavailable())?;
    }
    if user != p.user_id {
        return Ok(PluginHttpResponse::ok_json(&assignment));
    }
    let owner = caller(p).owner;
    let bot = rt
        .import_legacy_bot(
            &owner,
            id,
            row["name"].as_str().ok_or("invalid name")?,
            row["system_prompt"].as_str().unwrap_or_default(),
        )
        .await?;
    Ok(PluginHttpResponse::ok_json(&bot))
}
