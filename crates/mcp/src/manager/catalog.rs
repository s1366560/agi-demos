//! Discovery and dispatch against a specific MCP client and tool revision.
use super::*;
use crate::secret_store::PersistedMcpTransportConfig;

impl ServerEntry {
    pub(super) fn ready(&self) -> bool {
        self.persisted.enabled
            && self.client.tools_changed_generation() == self.last_synced_gen
            && match self.client.as_ref() {
                ConnectedTransport::Stdio(c) => c.is_connected(),
                ConnectedTransport::Ws(c) => c.is_connected(),
                ConnectedTransport::Http(_) => true,
            }
    }

    fn receipt(&self, info: &McpToolInfo, durable: bool) -> CoreResult<String> {
        if durable {
            // Stored Bot grants bind to endpoint, authorization and schema.
            return binding(&self.endpoint, info);
        }
        // A model step only holds the registration it actually discovered.
        let mut digest = Sha256::new();
        digest.update(self.registration.to_le_bytes());
        digest.update(self.last_synced_gen.to_le_bytes());
        binding(&digest.finalize().into(), info)
    }
}

impl McpManager {
    /// Read definition, risk and binding atomically. A durable Bot grant can
    /// survive a host restart, unlike an individual model step's snapshot.
    pub async fn catalog_entries(
        &self,
        durable: bool,
    ) -> CoreResult<Vec<(ToolDefinition, ToolRiskMetadata, String)>> {
        let entries = self.servers.read().await;
        let mut tools = Vec::new();
        for (name, entry) in entries.iter().filter(|(_, entry)| entry.ready()) {
            for info in &entry.tools {
                tools.push((
                    info.to_tool_definition(name),
                    info.risk_metadata(),
                    entry.receipt(info, durable)?,
                ));
            }
        }
        Ok(tools)
    }

    pub async fn bound_definitions(&self) -> CoreResult<Vec<(ToolDefinition, String)>> {
        Ok(self
            .catalog_entries(true)
            .await?
            .into_iter()
            .map(|(def, _, receipt)| (def, receipt))
            .collect())
    }

    pub async fn call_bound(&self, tool: &str, expected: &str, args: Value) -> CoreResult<Value> {
        self.call_scoped(tool, Some(expected), true, None, args, None)
            .await
    }

    pub async fn call_discovered(
        &self,
        tool: &str,
        expected: Option<&str>,
        workspace_root: Option<&str>,
        args: Value,
    ) -> CoreResult<ToolResult> {
        let result = self
            .call_scoped(tool, expected, false, workspace_root, args, None)
            .await?;
        parse_mcp_call_result(&result)
    }

    // Capture the checked client under the catalog lock, then release it
    // before awaiting the remote request.
    pub async fn call_scoped(
        &self,
        tool: &str,
        expected: Option<&str>,
        durable: bool,
        workspace_root: Option<&str>,
        args: Value,
        meta: Option<Value>,
    ) -> CoreResult<Value> {
        let (server, raw_tool) = parse_namespaced_tool(tool)
            .ok_or_else(|| CoreError::ToolObservation("Invalid MCP tool name".into()))?;
        let client = {
            let guard = self.servers.read().await;
            let entry = guard
                .get(server)
                .filter(|e| e.ready())
                .ok_or_else(|| CoreError::ToolObservation("MCP server unavailable".into()))?;
            // A pinned session must not use a project process that followed
            // the active desktop workspace to a different directory. Bot
            // bindings already include the endpoint's exact working directory.
            if !durable && !entry.sidecar_owners.is_empty() {
                if let PersistedMcpTransportConfig::Stdio {
                    cwd: Some(root), ..
                } = &entry.persisted.transport
                {
                    if workspace_root != Some(root.as_str()) {
                        return Err(CoreError::ToolObservation(
                            "MCP workspace changed after authorization".into(),
                        ));
                    }
                }
            }
            let info = entry
                .tools
                .iter()
                .find(|info| info.name == raw_tool)
                .ok_or_else(|| CoreError::ToolObservation("MCP tool unavailable".into()))?;
            if let Some(expected) = expected {
                if entry.receipt(info, durable)? != expected {
                    return Err(CoreError::ToolObservation(
                        "MCP tool changed after authorization".into(),
                    ));
                }
            }
            Arc::clone(&entry.client)
        };
        client
            .call_tool(raw_tool, args, meta)
            .await
            .map_err(|e| CoreError::Tool(e.to_string()))
    }
}
