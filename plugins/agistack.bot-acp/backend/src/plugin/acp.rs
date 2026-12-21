//! ACP v1 over a bounded, host-authorized duplex sandbox. The operator owns
//! launch configuration. This protocol client only sees scoped endpoint names.
use std::io;
use std::path::PathBuf;

use agistack_plugin_sdk::native::{
    sandbox_duplex::{SandboxEndpoint, SandboxOpen, ScopedSandboxHandle, MAX_FRAME},
    EffectState,
};

use super::*;

mod agi;

pub(super) fn authorize(host: &ScopedHostApi, p: &PrincipalContext) -> RuntimeResult<()> {
    if host.effects().state() != EffectState::Active {
        return Err(error("ACP adapter unloading"));
    }
    host.verify_identity(p)?;
    host.check_principal_permission(p, "agistack.bot-acp:use")?;
    for cap in ["process:acp", DUPLEX_CAPABILITY, "event:handle:bot.acp.v1"] {
        host.require_capability(&p.tenant_id, cap)?;
    }
    Ok(())
}

async fn revoked(host: &ScopedHostApi, p: &PrincipalContext) {
    while authorize(host, p).is_ok() {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn endpoints(
    host: &ScopedHostApi,
    p: &PrincipalContext,
) -> RuntimeResult<Vec<SandboxEndpoint>> {
    tokio::time::timeout(Duration::from_secs(3), host.sandbox_endpoints(p))
        .await
        .map_err(|_| error("ACP endpoint discovery timed out"))?
}

pub(super) async fn list(host: &ScopedHostApi, p: &PrincipalContext) -> RuntimeResult<Value> {
    let endpoints = endpoints(host, p).await?;
    let mut targets = vec![];
    let mut descriptions = vec![];
    for ep in endpoints {
        let target = format!("acp:{}", ep.name);
        if ep.available {
            targets.push(target.clone());
        }
        descriptions.push(json!({
            "target":target,"transport":ep.transport,"workspace":ep.workspace,
            "allow_network":ep.allow_network,"binding":ep.binding,"available":ep.available,
        }));
    }
    Ok(
        json!({"status":"completed","text":"","targets":targets,"endpoints":descriptions,"selected_files_v1":true}),
    )
}

pub(super) async fn validate_start(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    req: &Request,
) -> RuntimeResult<u64> {
    let endpoint = endpoints(host, p)
        .await?
        .into_iter()
        .find(|ep| {
            ep.available
                && req.target.strip_prefix("acp:") == Some(&ep.name)
                && (req.binding == ep.binding
                    || (ep.transport == "local_stdio" && req.binding.is_empty()))
                && req.workspace <= ep.workspace
                && (!req.allow_network || ep.allow_network)
                && (req.files.is_empty() || req.workspace != WorkspaceAccess::None)
        })
        .ok_or_else(|| error("ACP endpoint unavailable, changed or denied"))?;
    authorize(host, p)?;
    Ok(endpoint.timeout_ms)
}

pub(super) async fn drive(
    host: ScopedHostApi,
    p: PrincipalContext,
    req: Request,
    mut worker: Worker,
) -> Value {
    if *worker.stop.borrow() {
        return update("cancelled", "Cancelled before launch");
    }
    let Some(receipts) = worker.receipts.clone() else {
        return update("failed", "ACP receipt service unavailable");
    };
    let mut stop = worker.stop.clone();
    let Some(until) = worker.until else {
        return update("failed", "ACP endpoint timeout unavailable");
    };
    let launch = SandboxOpen {
        name: req
            .target
            .strip_prefix("acp:")
            .unwrap_or_default()
            .to_string(),
        binding: req.binding,
        workspace: req.workspace,
        files: req.files,
        allow_network: req.allow_network,
        timeout_ms: until.saturating_duration_since(Instant::now()).as_millis() as u64,
    };
    let io = tokio::select! {
        biased;
        _=stop.changed()=>return update("cancelled","Cancelled before prompt delivery"),
        _=revoked(&host,&p)=>return update("failed","ACP authorization revoked before launch"),
        _=tokio::time::sleep_until(until)=>return update("failed","ACP launch timed out"),
        result=host.sandbox_open(&p,launch)=>match result {
            Ok(io)=>io,
            Err(_)=>return update("failed","Cannot open authorized ACP sandbox"),
        }
    };
    let cwd = PathBuf::from(io.cwd());
    let mut client = Client {
        host: host.clone(),
        principal: p.clone(),
        receipts,
        requests: Default::default(),
        io,
        buffer: vec![],
        session: String::new(),
        pending: None,
        answer: String::new(),
        prompt_id: None,
        agistack: false,
        approvals: Default::default(),
        cursor: false,
    };
    let mut response = tokio::select! {
        biased;
        _ = stop.changed() => client.cancel().await,
        _ = revoked(&host,&p) => update("unknown","ACP authorization revoked. Verify the outcome before retrying."),
        _ = tokio::time::sleep_until(until) => {
            let _ = client.cancel().await;
            update("unknown","ACP timed out. Check the outcome before retrying.")
        },
        result = client.run(&cwd,&req.message,&mut worker) => match result {
            Ok(v) => v,
            Err(_) if client.prompt_id.is_some() => update("unknown","Agent disconnected or sent an invalid reply"),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => update(
                "failed", "ACP authentication required. Sign in to the configured agent on the host before retrying."
            ),
            Err(_) => update("failed","ACP initialization failed"),
        },
    };
    let collect = req.workspace == WorkspaceAccess::Changes
        && response["status"] == "completed"
        && !*stop.borrow();
    let close = tokio::time::timeout(Duration::from_secs(5), client.io.close(collect)).await;
    if collect {
        match close {
            Ok(Ok(files)) if !*stop.borrow() && authorize(&host, &p).is_ok() => {
                response["changes"] = json!(files)
            }
            _ => {
                return update(
                    "unknown",
                    "Workspace candidate changes could not be verified. No changes applied.",
                )
            }
        }
    }
    response
}

struct Client {
    host: ScopedHostApi,
    principal: PrincipalContext,
    receipts: Receipts,
    requests: std::collections::BTreeSet<String>,
    io: ScopedSandboxHandle,
    buffer: Vec<u8>,
    session: String,
    pending: Option<Value>,
    answer: String,
    prompt_id: Option<u32>,
    agistack: bool,
    approvals: agi::Approvals,
    cursor: bool,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid ACP frame")
}

impl Client {
    async fn policy(&mut self, operation: &str, input: Value) -> io::Result<Value> {
        require_authority(&self.host, &self.principal, &AcpBridge).map_err(|_| invalid())?;
        if self.host.has_stream_policy() {
            self.host
                .stream_policy(&self.principal, operation, input)
                .await
                .map_err(|_| invalid())
        } else {
            crate::policy::dispatch(operation, input).ok_or_else(invalid)
        }
    }

    async fn dispatch(&mut self, frame: Value, decision: Option<&str>) -> io::Result<()> {
        self.receipts
            .begin_dispatch(decision)
            .await
            .map_err(|_| invalid())?;
        // A concurrent cancellation after this point may only cancel the
        // prompt. Never answer the same permission again on a partial write.
        if decision.is_some() {
            self.pending = None;
        }
        self.write(frame).await?;
        self.receipts
            .dispatched(decision)
            .await
            .map_err(|_| invalid())
    }

    async fn write(&mut self, mut frame: Value) -> io::Result<()> {
        require_authority(&self.host, &self.principal, &AcpBridge).map_err(|_| invalid())?;
        frame["jsonrpc"] = json!("2.0");
        let mut buf = serde_json::to_vec(&frame)?;
        buf.push(b'\n');
        self.io.send(&buf).await.map_err(|_| invalid())
    }

    async fn read(&mut self) -> io::Result<Value> {
        // Keep partial frames when select! switches from prompt to cancellation.
        let mut offset = 0;
        loop {
            if let Some(n) = self.buffer[offset..].iter().position(|b| *b == b'\n') {
                let end = offset + n + 1;
                if end > MAX_FRAME {
                    return Err(invalid());
                }
                let frame: Value = serde_json::from_slice(&self.buffer[..end])?;
                self.buffer.drain(..end);
                if frame["jsonrpc"] != "2.0" {
                    return Err(invalid());
                }
                return Ok(frame);
            }
            offset = self.buffer.len();
            if offset >= MAX_FRAME {
                return Err(invalid());
            }
            let chunk = self
                .io
                .receive()
                .await
                .map_err(|_| invalid())?
                .ok_or_else(invalid)?;
            self.buffer.extend_from_slice(&chunk);
        }
    }

    async fn prompt_receipt(&mut self, result: &Value) -> io::Result<Value> {
        let text = result["text"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.answer);
        let input = json!({"text":text,"cursor":self.cursor});
        let receipt = self.policy("acp.result", input).await?;
        let status = receipt["status"].as_str().ok_or_else(invalid)?;
        let text = receipt["text"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= MAX_BYTES)
            .ok_or_else(invalid)?;
        if !matches!(status, "completed" | "failed" | "unknown") {
            return Err(invalid());
        }
        // A pure policy cannot provide file changes or additional permissions.
        Ok(update(status, text))
    }

    async fn cancel(&mut self) -> Value {
        let Some(prompt_id) = self.prompt_id else {
            return update("cancelled", "Cancelled before prompt delivery");
        };
        // session/cancel is a notification. Only the response to the active
        // prompt can tell us if we actually stopped it or lost the race.
        let receipt = tokio::time::timeout(Duration::from_millis(900), async {
            if let Some(id) = self.pending.take().filter(|v| !v.is_object()) {
                self.write(json!({"id":id,"result":{"outcome":{"outcome":"cancelled"}}}))
                    .await?;
            }
            self.write(json!({"method":"session/cancel","params":{"sessionId":self.session}}))
                .await?;
            loop {
                let frame = self.read().await?;
                if self.agistack && self.approvals.inline_ack(&frame) {
                    continue;
                }
                if frame["method"] == "session/update"
                    && frame["params"]["sessionId"] == self.session
                {
                    let note = &frame["params"]["update"];
                    if note["sessionUpdate"] == "agent_message_chunk"
                        && note["content"]["type"] == "text"
                    {
                        let chunk = note["content"]["text"].as_str().ok_or_else(invalid)?;
                        if self.answer.len() + chunk.len() > MAX_BYTES {
                            return Err(invalid());
                        }
                        self.answer.push_str(chunk);
                    }
                    continue;
                }
                if !frame["method"].is_null() || frame["id"] != prompt_id {
                    return Err(invalid());
                }
                let result = &frame["result"];
                return match result["stopReason"].as_str() {
                    Some("cancelled" | "aborted") => {
                        Ok(update("cancelled", "Agent confirmed cancellation"))
                    }
                    Some("end_turn" | "completed") => self.prompt_receipt(result).await,
                    _ => Err(invalid()),
                };
            }
        })
        .await;
        match receipt {
            Ok(Ok(status)) => status,
            _ => update(
                "unknown",
                "ACP cancellation was not confirmed. Verify the outcome before retrying.",
            ),
        }
    }

    async fn run(
        &mut self,
        cwd: &std::path::Path,
        message: &str,
        worker: &mut Worker,
    ) -> io::Result<Value> {
        self.write(json!({"id":1,"method":"initialize","params":{
            "protocolVersion":1,"clientCapabilities":{},
            "clientInfo":{"name":"agistack-bot","version":env!("CARGO_PKG_VERSION")}
        }}))
        .await?;
        let hello = self.response(1, worker).await?;
        if hello["protocolVersion"] != 1 {
            return Ok(update("failed", "Unsupported ACP protocol version"));
        }
        self.agistack = hello["agentInfo"]["name"] == "agistack-host";
        self.cursor = hello["authMethods"]
            .as_array()
            .is_some_and(|methods| methods.iter().any(|method| method["id"] == "cursor_login"));
        self.write(json!({"id":2,"method":"session/new","params":{"cwd":cwd,"mcpServers":[]}}))
            .await?;
        let session = self.response(2, worker).await?;
        self.session = session["sessionId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 1024)
            .ok_or_else(invalid)?
            .to_string();
        self.receipts
            .session(&self.session)
            .await
            .map_err(|_| invalid())?;
        let prompt = self.policy("acp.prompt", json!(message)).await?;
        let text = prompt
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= MAX_BYTES)
            .ok_or_else(invalid)?;
        let id: u32 = 3;
        self.prompt_id = Some(id);
        self.dispatch(
            json!({"id":id,"method":"session/prompt","params":{
                "sessionId":self.session, "prompt":[{"type":"text","text":text}]
            }}),
            None,
        )
        .await?;
        let result = self.response(id, worker).await?;
        match result["stopReason"].as_str() {
            Some("awaiting_human" | "awaitinghuman") => Ok(agistack_bot_bridge::intervention(
                result["pauseCode"].as_str(),
                true,
            )),
            Some("end_turn" | "completed") => self.prompt_receipt(&result).await,
            Some("cancelled" | "aborted") => Ok(update("cancelled", "Agent cancelled the turn")),
            Some("max_tokens" | "max_turn_requests" | "refusal" | "error" | "maxsteps") => Ok(
                update("failed", "ACP agent stopped without completing the request"),
            ),
            _ => Err(invalid()),
        }
    }

    async fn response(&mut self, mut id: u32, worker: &mut Worker) -> io::Result<Value> {
        loop {
            let frame = self.read().await?;
            let params = &frame["params"];
            let session_ok = !self.session.is_empty() && params["sessionId"] == self.session;
            match frame["method"].as_str() {
                Some("session/update") if session_ok => {
                    let note = &params["update"];
                    match note["sessionUpdate"].as_str() {
                        Some("agent_message_chunk") if note["content"]["type"] == "text" => {
                            let delta = note["content"]["text"].as_str().ok_or_else(invalid)?;
                            if self.answer.len() + delta.len() > MAX_BYTES {
                                return Err(invalid());
                            }
                            self.answer.push_str(delta);
                            if !self.cursor
                                || self
                                    .policy(
                                        "acp.progress",
                                        json!({"text":self.answer,"cursor":true}),
                                    )
                                    .await?
                                    == true
                            {
                                worker
                                    .progress
                                    .send_replace(update("running", &self.answer));
                            }
                        }
                        Some("tool_call" | "tool_call_update") => {
                            let title = note["title"].as_str().unwrap_or("Agent tool activity");
                            worker.progress.send_replace(update("running", title));
                        }
                        Some("approval_required") if self.agistack => {
                            self.resolve_agi(worker, note).await?;
                            id = self.prompt_id.ok_or_else(invalid)?;
                        }
                        _ => {}
                    }
                }
                Some("session/request_permission") if session_ok && !frame["id"].is_null() => {
                    if !(frame["id"].is_number()
                        || frame["id"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && s.len() <= 1024))
                        || self.requests.len() >= 253
                        || !self.requests.insert(frame["id"].to_string())
                    {
                        return Err(invalid());
                    }
                    self.pending = Some(frame["id"].clone());
                    let tool = &params["toolCall"];
                    let title = tool["title"].as_str().unwrap_or("Agent permission");
                    let details = if tool["rawInput"].is_null() {
                        title.to_owned()
                    } else {
                        format!("{title}\n{}", tool["rawInput"])
                    };
                    let (approved, _, digest) = decision(self, worker, &details, false).await?;
                    let options = params["options"].as_array().ok_or_else(invalid)?;
                    let selected = self
                        .policy(
                            "acp.permission",
                            json!({"approved":approved,"options":options}),
                        )
                        .await?;
                    let outcome = if let Some(option) = selected.as_str() {
                        // Never accept a persistent or ambiguous grant from
                        // a guest, even if the remote peer reuses option IDs.
                        let kind = if approved {
                            "allow_once"
                        } else {
                            "reject_once"
                        };
                        let mut found = options.iter().filter(|o| o["optionId"] == option);
                        if option.is_empty()
                            || found.next().is_none_or(|o| o["kind"] != kind)
                            || found.next().is_some()
                        {
                            return Err(invalid());
                        }
                        json!({"outcome":"selected","optionId":option})
                    } else {
                        json!({"outcome":"cancelled"})
                    };
                    self.dispatch(
                        json!({"id":frame["id"],"result":{"outcome":outcome}}),
                        Some(&digest),
                    )
                    .await?;
                }
                Some(_) if !frame["id"].is_null() => {
                    self.write(json!({"id":frame["id"],"error":{"code":-32601,"message":"Unsupported client method"}})).await?;
                }
                Some(_) => {}
                // Some agents (including Cursor) advertise auth methods even
                // when already signed in. Only an explicit matching ACP error
                // establishes that login is needed. Never expose error.data.
                None if frame["id"] == id
                    && frame.get("result").is_none()
                    && frame["error"]["code"] == -32000 =>
                {
                    return Err(io::ErrorKind::PermissionDenied.into())
                }
                None if self.agistack && self.approvals.inline_ack(&frame) => (),
                None if frame["id"] == id
                    && frame.get("error").is_none()
                    && frame["result"].is_object() =>
                {
                    if self.agistack
                        && agi::paused(&frame, self.prompt_id)
                        && self.approvals.detached()
                        && frame["result"]["pauseCode"].is_null()
                    {
                        id = self.resume_agi()?;
                    } else {
                        return Ok(frame["result"].clone());
                    }
                }
                None => return Err(invalid()),
            }
        }
    }
}

async fn decision(
    client: &mut Client,
    worker: &mut Worker,
    details: &str,
    question: bool,
) -> io::Result<(bool, String, String)> {
    if details.len() > MAX_BYTES {
        return Err(invalid());
    }
    let id = Uuid::new_v4().to_string();
    worker
        .progress
        .send_replace(approval(&id, details, question));
    // A peer can disconnect while awaiting a human choice. Keep reading the
    // stream, preserving the approval card until a choice or an actual EOF.
    let response = loop {
        tokio::select! {
            command=worker.commands.recv()=>break command,
            frame=client.read()=>{
                let frame=frame?;
                if client.agistack && client.approvals.inline_ack(&frame) {
                    continue;
                }
                if client.agistack && agi::paused(&frame, client.prompt_id) && !client.approvals.paused {
                    client.approvals.paused=true;
                    continue;
                }
                if frame["method"]!="session/update" || frame["params"]["sessionId"]!=client.session || !frame["id"].is_null(){
                    return Err(invalid());
                }
                let note=&frame["params"]["update"];
                if client.agistack && note["sessionUpdate"]=="approval_required"
                    && !client.approvals.duplicate(note) {
                    return Err(invalid());
                }
                if note["sessionUpdate"]=="agent_message_chunk" && note["content"]["type"]=="text"{
                    let delta=note["content"]["text"].as_str().ok_or_else(invalid)?;
                    if client.answer.len()+delta.len()>MAX_BYTES {return Err(invalid());}
                    client.answer.push_str(delta);
                }
            }
        }
    };
    match response {
        Some(Control::Approve {
            id: actual,
            approved,
            text,
        }) if actual == id => {
            let digest = client.receipts.approval_digest(&id, approved, &text);
            Ok((approved, text, digest))
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod agi_tests;
