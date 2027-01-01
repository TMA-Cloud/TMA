//! Work handed to the worker so no request waits on it: deleting objects that
//! no row references, and linking new items into their folder's shares.

use serde_json::json;

use crate::jobs::queues;
use crate::models::files::orphans;
use crate::models::shares;
use crate::state::AppState;

/// Queue deletion of objects nothing points at, `delay` seconds from now; tries at once if the
/// queue is unreachable. What that cannot settle stays for the orphan scan.
pub async fn enqueue_object_cleanup(state: &AppState, keys: Vec<String>, reason: &str, delay: i64) {
    let mut keys: Vec<String> = keys.into_iter().filter(|k| !k.is_empty()).collect();
    keys.sort();
    keys.dedup();
    if keys.is_empty() {
        return;
    }
    if let Err(err) =
        state.jobs.send(queues::OBJECT_CLEANUP, json!({ "keys": keys, "reason": reason }), None, delay).await
    {
        tracing::warn!(error = %err, reason, "Object cleanup queue unavailable; deleting inline");
        if let Err(err) = delete_objects(state, &keys).await {
            tracing::warn!(error = %err, count = keys.len(), "Inline object cleanup failed");
        }
    }
}

/// Run one cleanup job in bounded batches; fails (and retries) on any error. A key
/// a row still points at stays: a save cut off after its commit queues its own object.
pub async fn delete_objects(state: &AppState, keys: &[String]) -> anyhow::Result<usize> {
    let mut deleted = 0;
    for chunk in keys.chunks(1000) {
        let used = orphans::referenced(&state.pool, chunk).await?;
        let chunk: Vec<String> = chunk.iter().filter(|key| !used.contains(*key)).cloned().collect();
        if chunk.is_empty() {
            continue;
        }
        let errors = state.storage.delete_many(&chunk).await?;
        if !errors.is_empty() {
            anyhow::bail!("{} object cleanup deletion(s) failed", errors.len());
        }
        deleted += chunk.len();
    }
    Ok(deleted)
}

/// Link items into every share the folder each of them is in now belongs to. The common
/// case (no such folder is shared) costs one query; the subtree write is a job.
pub async fn link_new_items(state: &AppState, owner: &str, item_ids: Vec<String>) {
    if item_ids.is_empty() {
        return;
    }
    match shares::any_parent_shared(&state.pool, &item_ids, owner).await {
        Ok(false) => {}
        Ok(true) => {
            let data = json!({ "ownerId": owner, "itemIds": item_ids });
            if let Err(err) = state.jobs.send(queues::SHARE_LINKING, data, Some(owner), 0).await {
                tracing::warn!(error = %err, "Share-link queue unavailable; linking inline");
                if let Err(err) = apply_share_linking(state, owner, &item_ids).await {
                    tracing::warn!(error = %err, "Failed to auto-link new items to parent share");
                }
            }
        }
        Err(err) => tracing::warn!(error = %err, "Failed to check parent shares"),
    }
}

/// One share-linking job; idempotent.
pub async fn apply_share_linking(state: &AppState, owner: &str, item_ids: &[String]) -> anyhow::Result<usize> {
    let mappings = shares::link_to_parent_shares(&state.pool, item_ids, owner).await?;
    let mut tokens: Vec<&String> = mappings.iter().map(|(_, s)| s).collect();
    tokens.sort();
    tokens.dedup();
    shares::forget_tokens(&state.cache, tokens).await;
    Ok(mappings.len())
}
