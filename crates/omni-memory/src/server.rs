//! MCP over HTTP ("streamable HTTP", always answering with plain JSON), only
//! on this computer. Each agent session has its own token.

use crate::tools::{self, Scope};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{ALLOW, AUTHORIZATION, CONTENT_TYPE, ORIGIN};
use hyper::{Method, Request, Response, StatusCode, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use omni_store::Store;
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

const MAX_BODY: usize = 64 * 1024;

struct Shared {
    store: Arc<Store>,
    scopes: Mutex<HashMap<String, Scope>>,
}

impl Shared {
    fn scopes(&self) -> MutexGuard<'_, HashMap<String, Scope>> {
        self.scopes.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Runs until dropped.
pub struct Server {
    shared: Arc<Shared>,
    url: String,
    task: JoinHandle<()>,
}

/// One session's access, which ends when this is dropped.
pub struct Grant {
    shared: Arc<Shared>,
    pub url: String,
    pub token: String,
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.shared.scopes().remove(&self.token);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    pub async fn start(store: Arc<Store>) -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let url = format!("http://{}/mcp", listener.local_addr()?);
        let shared = Arc::new(Shared {
            store,
            scopes: Mutex::default(),
        });
        let task = tokio::spawn(listen(listener, shared.clone()));
        Ok(Self { shared, url, task })
    }

    pub fn grant(&self, scope: Scope) -> Grant {
        // Two random UUIDs: 244 bits from the system's random source.
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        self.shared.scopes().insert(token.clone(), scope);
        Grant {
            shared: self.shared.clone(),
            url: self.url.clone(),
            token,
        }
    }
}

async fn listen(listener: TcpListener, shared: Arc<Shared>) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                tracing::warn!("memory server: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            let service = service_fn(|req| {
                let shared = shared.clone();
                async move { Ok::<_, Infallible>(answer(&shared, req).await) }
            });
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

type Reply = Response<Full<Bytes>>;

fn empty(status: StatusCode) -> Reply {
    let mut r = Response::new(Full::default());
    *r.status_mut() = status;
    r
}

async fn answer(shared: &Shared, req: Request<Incoming>) -> Reply {
    // Agents are not browsers: a web page has no business here.
    if req.headers().contains_key(ORIGIN) {
        return empty(StatusCode::FORBIDDEN);
    }
    let token = req.headers().get(AUTHORIZATION);
    let token = token
        .and_then(|v| v.to_str().ok()?.strip_prefix("Bearer "))
        .unwrap_or_default();
    let Some(scope) = shared.scopes().get(token).cloned() else {
        return empty(StatusCode::UNAUTHORIZED);
    };
    if req.uri().path() != "/mcp" {
        return empty(StatusCode::NOT_FOUND);
    }
    if req.method() != Method::POST {
        // No event stream and no server-side session to end.
        let mut r = empty(StatusCode::METHOD_NOT_ALLOWED);
        r.headers_mut()
            .insert(ALLOW, "POST".parse().expect("valid"));
        return r;
    }
    let Ok(body) = Limited::new(req.into_body(), MAX_BODY).collect().await else {
        return empty(StatusCode::PAYLOAD_TOO_LARGE);
    };
    let Ok(msg) = serde_json::from_slice(&body.to_bytes()) else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let Some(reply) = tools::handle(&shared.store, &scope, &msg) else {
        return empty(StatusCode::ACCEPTED);
    };
    let mut r = Response::new(Full::from(reply.to_string()));
    r.headers_mut()
        .insert(CONTENT_TYPE, "application/json".parse().expect("valid"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::{ProviderId, TaskId};
    use serde_json::{Value, json};
    use std::path::Path;

    #[tokio::test]
    async fn answers_only_with_a_valid_token() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let project = store.add_project("p", Path::new("/tmp/p")).unwrap().id;
        let server = Server::start(store).await.unwrap();
        let grant = server.grant(Scope {
            project,
            task: TaskId::new(),
            provider: ProviderId::Kimi,
            preset: Default::default(),
            lead: false,
        });
        let (url, token) = (grant.url.clone(), grant.token.clone());
        let client = reqwest::Client::new();
        let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
        let post = |token: &str| client.post(&url).bearer_auth(token).json(&list);

        let reply = post(&token).send().await.unwrap();
        let reply: Value = reply.json().await.unwrap();
        assert_eq!(reply["result"]["tools"][0]["name"], "memory_search");

        let status = async |r: reqwest::RequestBuilder| r.send().await.unwrap().status().as_u16();
        assert_eq!(status(post("")).await, 401);
        assert_eq!(status(client.post(&url).json(&list)).await, 401);
        assert_eq!(
            status(post(&token).header("Origin", "http://localhost")).await,
            403
        );
        assert_eq!(status(client.get(&url).bearer_auth(&token)).await, 405);
        assert_eq!(
            status(post(&token).body(" ".repeat(MAX_BODY + 1))).await,
            413
        );
        assert_eq!(status(post(&token).body("{")).await, 400);
        let event = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert_eq!(status(post(&token).json(&event)).await, 202);
        drop(grant);
        assert_eq!(status(post(&token)).await, 401);
    }
}
