use crate::config::DEFAULT_MAX_REQUEST_BYTES;
use crate::oauth::{ProxyClientPool, refresh_account_tokens, resolve_active_credential};
use crate::registry::{KernelError, KernelRegistry, ManagedAccount};
use bytes::Bytes;
use dashmap::DashMap;
use futures_util::StreamExt as _;
use gateway_platform::codex_oauth::{CodexKernelEnvelope, assemble_codex_outbound_headers};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use http_body_util::BodyExt as _;
use http_body_util::combinators::BoxBody;
use hyper::body::Frame;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

pub type KernelBody = BoxBody<Bytes, Infallible>;

pub fn full_body(bytes: impl Into<Bytes>) -> KernelBody {
    http_body_util::Full::new(bytes.into()).boxed()
}

struct ChannelBody {
    rx: mpsc::Receiver<Bytes>,
    _inflight: InflightGuard,
    _cancel_cleanup: Option<CancelCleanup>,
}

impl hyper::body::Body for ChannelBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

struct InflightGuard(Arc<AtomicUsize>);

impl InflightGuard {
    fn enter(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct InflightCancels {
    tokens: DashMap<String, watch::Sender<bool>>,
}

impl InflightCancels {
    pub(crate) fn register(&self, request_id: &str) -> (watch::Receiver<bool>, CancelCleanup) {
        let (tx, rx) = watch::channel(false);
        self.tokens.insert(request_id.to_owned(), tx);
        (
            rx,
            CancelCleanup {
                map: self.tokens.clone(),
                key: request_id.to_owned(),
            },
        )
    }

    pub fn signal(&self, request_id: &str) -> bool {
        if let Some(entry) = self.tokens.get(request_id) {
            let _ = entry.value().send(true);
            true
        } else {
            false
        }
    }
}

pub(crate) struct CancelCleanup {
    map: DashMap<String, watch::Sender<bool>>,
    key: String,
}

impl Drop for CancelCleanup {
    fn drop(&mut self) {
        self.map.remove(&self.key);
    }
}

pub struct UpstreamStreamReply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: KernelBody,
}

fn should_forward_upstream_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !matches!(
        lower.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "content-encoding"
    )
}

fn prepare_outbound_body(envelope: &CodexKernelEnvelope) -> Result<Vec<u8>, KernelError> {
    let mut val = serde_json::to_value(&envelope.body).map_err(|e| {
        KernelError::new(
            400,
            "invalid_request",
            format!("failed serializing codex payload: {e}"),
        )
    })?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("stream".to_owned(), serde_json::Value::Bool(true));
        obj.insert("store".to_owned(), serde_json::Value::Bool(false));
    }
    serde_json::to_vec(&val).map_err(|e| {
        KernelError::new(
            500,
            "serialize_failed",
            format!("failed encoding codex request body: {e}"),
        )
    })
}

#[allow(clippy::too_many_arguments)]
async fn send_once(
    client: &reqwest::Client,
    url: &str,
    body_bytes: &[u8],
    envelope: &CodexKernelEnvelope,
    access_token: &str,
    chatgpt_account_id: Option<&str>,
    cookie_header: Option<&str>,
    cancel_rx: Option<&mut watch::Receiver<bool>>,
) -> Result<reqwest::Response, KernelError> {
    let headers = assemble_codex_outbound_headers(
        envelope,
        Some(access_token),
        chatgpt_account_id,
        false,
    );
    let mut req = client
        .post(url)
        .timeout(Duration::from_secs(600))
        .body(body_bytes.to_vec());
    for (k, v) in headers {
        req = req.header(k, v);
    }
    if let Some(cookie) = cookie_header.filter(|c| !c.is_empty()) {
        req = req.header(reqwest::header::COOKIE, cookie);
    }
    let send_fut = req.send();
    let resp = match cancel_rx {
        Some(rx) => {
            tokio::select! {
                biased;
                _ = async {
                    if *rx.borrow() {
                        return;
                    }
                    while rx.changed().await.is_ok() {
                        if *rx.borrow() {
                            return;
                        }
                    }
                } => {
                    return Err(KernelError::new(499, "request_cancelled", "request cancelled before upstream response"));
                }
                res = send_fut => {
                    res.map_err(|e| {
                        KernelError::new(502, "upstream_transport_error", format!("upstream codex request failed: {e}"))
                    })?
                }
            }
        }
        None => send_fut.await.map_err(|e| {
            KernelError::new(
                502,
                "upstream_transport_error",
                format!("upstream codex request failed: {e}"),
            )
        })?,
    };
    Ok(resp)
}

pub async fn dispatch_codex_responses(
    registry: &KernelRegistry,
    clients: &ProxyClientPool,
    cancels: &InflightCancels,
    raw_body: &[u8],
) -> Result<UpstreamStreamReply, KernelError> {
    let mut envelope: CodexKernelEnvelope = serde_json::from_slice(raw_body).map_err(|e| {
        KernelError::new(
            400,
            "invalid_request",
            format!("invalid CodexKernelEnvelope JSON: {e}"),
        )
    })?;

    let acct_ref = envelope.account.as_ref().map(|a| a.account_ref.as_str());
    let exp_env_gen = envelope.account.as_ref().map(|a| a.env_generation);
    let exp_binding_gen = envelope.account.as_ref().and_then(|a| a.binding_generation);

    let acct: ManagedAccount =
        registry.lookup_account_for_dispatch(acct_ref, exp_env_gen, exp_binding_gen)?;

    let max_bytes = acct.env.max_request_bytes.unwrap_or(DEFAULT_MAX_REQUEST_BYTES);
    if (raw_body.len() as u64) > max_bytes {
        return Err(KernelError::new(
            413,
            "payload_too_large",
            format!("request body exceeds account max_request_bytes ({max_bytes})"),
        ));
    }

    // Ensure the account's stable device_id is propagated as installation_id when absent.
    let opts = envelope.options.get_or_insert_with(Default::default);
    if opts
        .installation_id
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        opts.installation_id = Some(acct.env.device_id.clone());
    }

    let (mut access_token, mut chatgpt_account_id, has_refresh) =
        resolve_active_credential(registry, clients, &acct).await?;

    let client = clients.client_for(
        &acct.env.account_ref,
        &acct.env.proxy_url,
        acct.env.proxy_required,
    )?;
    let body_bytes = prepare_outbound_body(&envelope)?;
    let url = format!("{}/responses", registry.codex_base_url.trim_end_matches('/'));

    let inflight = InflightGuard::enter(Arc::clone(&acct.inflight));
    let cancel_pair = envelope
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|rid| cancels.register(rid));
    let (mut cancel_rx, cancel_cleanup) = match cancel_pair {
        Some((rx, cleanup)) => (Some(rx), Some(cleanup)),
        None => (None, None),
    };

    let cookie_header = clients.cookie_header_for(&acct.env.account_ref);
    let mut resp = send_once(
        &client,
        &url,
        &body_bytes,
        &envelope,
        &access_token,
        chatgpt_account_id.as_deref(),
        cookie_header.as_deref(),
        cancel_rx.as_mut(),
    )
    .await?;
    clients.record_set_cookies(&acct.env.account_ref, resp.headers());

    // Automatic single-shot 401 refresh & retry when refresh_token is available.
    if resp.status() == StatusCode::UNAUTHORIZED && has_refresh {
        tracing::info!(
            account_ref = %acct.env.account_ref,
            "codex upstream returned 401; refreshing OAuth token and retrying once"
        );
        if let Ok(refreshed) = refresh_account_tokens(registry, clients, &acct).await {
            access_token = refreshed.access_token;
            if refreshed.chatgpt_account_id.is_some() {
                chatgpt_account_id = refreshed.chatgpt_account_id;
            }
            let retry_cookie = clients.cookie_header_for(&acct.env.account_ref);
            resp = send_once(
                &client,
                &url,
                &body_bytes,
                &envelope,
                &access_token,
                chatgpt_account_id.as_deref(),
                retry_cookie.as_deref(),
                cancel_rx.as_mut(),
            )
            .await?;
            clients.record_set_cookies(&acct.env.account_ref, resp.headers());
        }
    }

    let status = resp.status();
    let mut out_headers = HeaderMap::new();
    for (name, value) in resp.headers() {
        if should_forward_upstream_header(name.as_str()) {
            out_headers.append(name.clone(), value.clone());
        }
    }
    // Real chatgpt.com/backend-api/codex/responses omits Content-Type on HTTP/2 200 SSE streams;
    // gateway-upstream checks Content-Type for `text/event-stream` to engage the SSE framer.
    if status.is_success() && !out_headers.contains_key(http::header::CONTENT_TYPE) {
        out_headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
    }
    out_headers.insert(
        HeaderName::from_static("x-kin-upstream-sent"),
        HeaderValue::from_static("1"),
    );
    out_headers.insert(
        HeaderName::from_static("x-codex-transport"),
        HeaderValue::from_static("http-sse"),
    );

    let (tx, rx) = mpsc::channel::<Bytes>(64);
    tokio::spawn(async move {
        let mut stream = resp.bytes_stream();
        loop {
            let next = match cancel_rx.as_mut() {
                Some(crx) => {
                    tokio::select! {
                        biased;
                        _ = async {
                            if *crx.borrow() {
                                return;
                            }
                            while crx.changed().await.is_ok() {
                                if *crx.borrow() {
                                    return;
                                }
                            }
                        } => None,
                        chunk = stream.next() => chunk,
                    }
                }
                None => stream.next().await,
            };
            match next {
                Some(Ok(bytes)) if !bytes.is_empty() => {
                    if tx.send(bytes).await.is_err() {
                        break;
                    }
                }
                Some(Ok(_)) => continue,
                Some(Err(err)) => {
                    tracing::debug!(error = %err, "upstream codex stream ended with error");
                    break;
                }
                None => break,
            }
        }
    });

    let body = ChannelBody {
        rx,
        _inflight: inflight,
        _cancel_cleanup: cancel_cleanup,
    }
    .boxed();

    Ok(UpstreamStreamReply {
        status,
        headers: out_headers,
        body,
    })
}
