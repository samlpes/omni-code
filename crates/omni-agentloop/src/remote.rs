//! The tools of our own MCP server, offered next to the built-in ones. The
//! server enforces the policy for them.

use omni_adapters::ToolServer;
use serde_json::{Value, json};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(10);

pub struct Remote {
    client: reqwest::Client,
    server: ToolServer,
    names: Vec<String>,
}

impl Remote {
    /// Adds the server's tools to `tools`; `None` if it does not answer.
    pub async fn connect(
        client: reqwest::Client,
        server: &ToolServer,
        tools: &mut Value,
    ) -> Option<Self> {
        let mut remote = Self {
            client,
            server: server.clone(),
            names: Vec::new(),
        };
        let listed = remote.request("tools/list", json!({})).await?;
        for t in listed["tools"].as_array()? {
            remote.names.push(t["name"].as_str()?.into());
            tools
                .as_array_mut()?
                .push(json!({"type": "function", "function": {
                    "name": t["name"],
                    "description": t["description"],
                    "parameters": t["inputSchema"],
                }}));
        }
        Some(remote)
    }

    pub fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    /// The tool's text, and whether it is an error.
    pub async fn call(&self, name: &str, args: &Value) -> (String, bool) {
        let params = json!({"name": name, "arguments": args});
        let Some(r) = self.request("tools/call", params).await else {
            return ("The notes are not available right now".into(), true);
        };
        let text = r.pointer("/content/0/text").and_then(Value::as_str);
        (text.unwrap_or_default().into(), r["isError"] == true)
    }

    async fn request(&self, method: &str, params: Value) -> Option<Value> {
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let sent = self
            .client
            .post(&self.server.url)
            .bearer_auth(&self.server.token)
            .timeout(TIMEOUT)
            .json(&msg)
            .send();
        let mut reply: Value = sent.await.ok()?.json().await.ok()?;
        reply.get_mut("result").map(Value::take)
    }
}
