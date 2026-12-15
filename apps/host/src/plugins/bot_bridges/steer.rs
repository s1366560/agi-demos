use super::*;

impl Runtime {
    pub(super) async fn steer_request(
        &self,
        p: &PrincipalContext,
        mut req: Request,
    ) -> RuntimeResult<Value> {
        let steer = req
            .steer
            .take()
            .ok_or_else(|| error("Missing steering descriptor"))?;
        if !matches!(req.action.as_str(), "steer_submit" | "poll")
            || !req.target.starts_with("agent:")
            || req.task_id != steer.task_id
            || req.target != steer.target
            || (req.action == "steer_submit"
                && format!("{:x}", Sha256::digest(req.message.as_bytes())) != steer.digest)
        {
            return Err(error("Invalid steering descriptor"));
        }
        let sid = req.key(p);
        let message = (req.action == "steer_submit").then(|| std::mem::take(&mut req.message));
        req.action = "poll".into();
        let live = {
            let mut jobs = self.jobs.lock().await;
            if jobs.closed {
                return Err(error("adapter unloading"));
            }
            jobs.lookup(&sid)
                .map(|job| {
                    let running = !*job.stop.borrow() && !job.handle.is_finished();
                    job.respond(req, "").map(|v| (v, running))
                })
                .transpose()?
        };
        let (mut reply, running) = match live {
            Some(v) => v,
            None => (internal::recover(&self.host, p, &sid).await, false),
        };
        // Never start work from a query, a late submission, or a recovering adapter.
        let submit = running && reply["status"] == "running" && message.is_some();
        let mut payload = json!({"private":true,"session_id":sid,"mode":if submit{"submit"}else{"query"},
            "run_id":steer.run_id,"steer_id":steer.steer_id,"digest":steer.digest,"revision":steer.revision});
        if submit {
            payload["message"] = json!(message)
        }
        let result = self
            .host
            .events_request_to(p, internal::PROVIDER, internal::STEER, payload)
            .await;
        reply["steer"] = json!(steer);
        reply["steer_status"] = json!("unknown");
        if let Ok(receipt) = result {
            if receipt["session_id"] == sid
                && receipt["steer_id"] == steer.steer_id
                && receipt["run_id"] == steer.run_id
                && receipt.get("revision") == Some(&json!(steer.revision))
                && receipt["digest"] == steer.digest
            {
                reply["steer_status"] = receipt["status"].clone();
                reply["steer_event_seq"] = receipt["event_seq"].clone();
            }
        }
        Ok(reply)
    }
}
