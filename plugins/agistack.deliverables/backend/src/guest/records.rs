//! Keep legacy arrays readable. Each new card is an independent, atomic KV
//! write. The guest mount serializes calls, including a retry after a crash.
use super::*;
use agistack_deliverables_contracts::DeliverablePage;
use std::collections::BTreeMap;

async fn records(host: &GuestHostApi, sid: &str) -> Result<(String, Vec<String>), PluginError> {
    let prefix = format!("cards:{}:{sid}:", sid.len());
    let mut keys = host.storage_list(&prefix).await?;
    if keys.iter().any(|k| !k.starts_with(&prefix)) {
        return Err(PluginError::new("storage_decode", "invalid record prefix"));
    }
    keys.sort_unstable();
    Ok((prefix, keys))
}

async fn read_card(
    host: &GuestHostApi,
    sid: &str,
    key: &str,
) -> Result<DeliverableDto, PluginError> {
    host.storage_get(key)
        .await?
        .and_then(|v| serde_json::from_value::<DeliverableDto>(v).ok())
        .filter(|item| item.session_id == sid)
        .ok_or_else(|| PluginError::new("storage_decode", "missing or invalid card"))
}

pub(super) async fn append(
    host: &GuestHostApi,
    item: DeliverableDto,
) -> Result<DeliverableDto, PluginError> {
    let (prefix, keys) = records(host, &item.session_id).await?;
    for key in &keys {
        if key
            .strip_prefix(&prefix)
            .and_then(|k| k.split_once(':'))
            .map(|(_, id)| id)
            == Some(&item.id)
        {
            let previous = read_card(host, &item.session_id, key).await?;
            if previous
                != (DeliverableDto {
                    created_at_ms: previous.created_at_ms,
                    ..item
                })
            {
                return Err(PluginError::new(
                    "conflict",
                    "call_id reused with different arguments",
                ));
            }
            return Ok(previous);
        }
    }
    let key = format!("{prefix}{:016}:{}", keys.len(), item.id);
    let encoded = json!(item);
    if key.len() > 512 || encoded.to_string().len() > 240 * 1024 {
        return Err(PluginError::new(
            "too_large",
            "card exceeds the per-record storage budget",
        ));
    }
    host.storage_set(&key, encoded).await?;
    Ok(item)
}

pub(super) async fn clear(host: &GuestHostApi, sid: &str) -> Result<(), PluginError> {
    let (_, keys) = records(host, sid).await?;
    for chunk in keys.chunks(32) {
        host.storage_delete_many(chunk).await?;
    }
    host.storage_delete(&kv_key(sid)).await?;
    Ok(())
}

pub(super) async fn read(
    host: &GuestHostApi,
    sid: &str,
    query: &BTreeMap<String, String>,
) -> Result<PluginHttpResponse, PluginError> {
    let paged = query.contains_key("limit") || query.contains_key("cursor");
    let (Ok(offset), Ok(limit)) = (
        query.get("cursor").map_or(Ok(0), |s| s.parse::<usize>()),
        query.get("limit").map_or(Ok(64), |s| s.parse::<usize>()),
    ) else {
        return Ok(error_json(400, "invalid cursor or limit"));
    };
    let legacy = legacy_items(host, sid).await?;
    let (_, keys) = records(host, sid).await?;
    let total = keys.len() + legacy.len();
    if offset > total || !(1..=64).contains(&limit) {
        return Ok(error_json(400, "invalid cursor or limit"));
    }
    let mut items = Vec::new();
    let mut bytes = 0;
    for i in offset..total.min(offset + limit) {
        let item = match legacy.get(i) {
            Some(item) => item.clone(),
            None => read_card(host, sid, &keys[i - legacy.len()]).await?,
        };
        bytes += json!(item).to_string().len();
        if bytes > 320 * 1024 {
            break;
        }
        items.push(item);
    }
    let next = offset + items.len();
    if next < total && (!paged || items.is_empty()) {
        return Ok(error_json(
            413,
            "use limit and cursor to read large histories",
        ));
    }
    if paged {
        ok_json(&DeliverablePage {
            items,
            next_cursor: (next < total).then_some(next),
        })
    } else {
        ok_json(&items)
    }
}
