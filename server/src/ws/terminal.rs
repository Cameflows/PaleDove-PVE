use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::http::HeaderMap;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;

use crate::i18n::{t, t_vars};
use crate::pve::types::{TerminalCmd, TerminalEvent, TerminalHandle};

const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Deserialize)]
struct ClientMsg {
    #[serde(rename = "type")]
    kind: Option<String>,
    data: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
}

fn normalize_host_port(raw: &str, scheme: Option<&str>) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if let Some((h, p)) = lower.rsplit_once(':') {
        if !h.contains(']') || lower.starts_with('[') {
            if (scheme == Some("http") && p == "80") || (scheme == Some("https") && p == "443") {
                return h.to_string();
            }
        }
    }
    lower
}

pub fn check_ws_origin(headers: &HeaderMap, binary: bool) -> Result<(), String> {
    if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if site == "cross-site" || site == "same-site" {
            return Err(t("terminal.forbiddenOrigin"));
        }
    }
    let host_raw = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) {
        let Ok(url) = url::Url::parse(origin) else {
            return Err(t("terminal.forbiddenOrigin"));
        };
        let origin_host_raw = match url.port() {
            Some(p) => format!("{}:{p}", url.host_str().unwrap_or("")),
            None => url.host_str().unwrap_or("").to_string(),
        };
        let origin_norm = normalize_host_port(&origin_host_raw, Some(url.scheme()));
        let host_norm = normalize_host_port(host_raw, Some(url.scheme()));
        if origin_norm != host_norm {
            return Err(t("terminal.forbiddenOrigin"));
        }
    } else if binary {
        return Err(t("terminal.forbiddenOrigin"));
    }
    Ok(())
}

pub async fn serve_terminal(
    mut socket: WebSocket,
    opened: Result<Result<TerminalHandle, String>, String>,
    binary: bool,
) {
    let handle = match opened {
        Ok(Ok(h)) => h,
        Ok(Err(reason)) => {
            if !binary {
                let _ = socket
                    .send(Message::Text(format!("\r\n\x1b[31m{reason}\x1b[0m\r\n").into()))
                    .await;
            }
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 1008,
                    reason: reason.chars().take(40).collect::<String>().into(),
                })))
                .await;
            return;
        }
        Err(err) => {
            let msg = t_vars("terminal.failed", &[("error", &err)]);
            if !binary {
                let _ = socket
                    .send(Message::Text(format!("\r\n\x1b[31m{msg}\x1b[0m\r\n").into()))
                    .await;
            }
            let _ = socket.close().await;
            return;
        }
    };

    let TerminalHandle { tx, mut rx } = handle;
    let (mut ws_tx, mut ws_rx) = socket.split();
    let idle = tokio::time::sleep(IDLE_TIMEOUT);
    tokio::pin!(idle);

    loop {
        tokio::select! {
            _ = &mut idle => {
                if !binary {
                    let msg = t("terminal.idle");
                    let _ = ws_tx.send(Message::Text(format!("\r\n\x1b[33m{msg}\x1b[0m\r\n").into())).await;
                }
                let _ = tx.send(TerminalCmd::Close);
                let _ = ws_tx.close().await;
                break;
            }
            ev = rx.recv() => {
                match ev {
                    Some(TerminalEvent::Data(bytes)) => {
                        if ws_tx.send(Message::Binary(bytes.into())).await.is_err() {
                            let _ = tx.send(TerminalCmd::Close);
                            break;
                        }
                    }
                    Some(TerminalEvent::Exit(reason)) => {
                        if !binary {
                            let msg = match reason {
                                Some(r) => t_vars("terminal.endedWith", &[("reason", &r)]),
                                None => t("terminal.ended"),
                            };
                            let _ = ws_tx.send(Message::Text(format!("\r\n\x1b[33m{msg}\x1b[0m\r\n").into())).await;
                        }
                        let _ = ws_tx.close().await;
                        break;
                    }
                    None => {
                        let _ = ws_tx.close().await;
                        break;
                    }
                }
            }
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Binary(b))) => {
                        if binary {
                            if b.len() > 1024 * 1024 {
                                let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1009, reason: "too large".into() }))).await;
                                let _ = tx.send(TerminalCmd::Close);
                                break;
                            }
                            let _ = tx.send(TerminalCmd::Input(b.to_vec()));
                            idle.as_mut().reset(tokio::time::Instant::now() + IDLE_TIMEOUT);
                        }
                    }
                    Some(Ok(Message::Text(txt))) => {
                        if !binary {
                            if let Ok(parsed) = serde_json::from_str::<ClientMsg>(&txt) {
                                match parsed.kind.as_deref() {
                                    Some("input") => {
                                        if let Some(d) = parsed.data {
                                            let _ = tx.send(TerminalCmd::Input(d.into_bytes()));
                                            idle.as_mut().reset(tokio::time::Instant::now() + IDLE_TIMEOUT);
                                        }
                                    }
                                    Some("resize") => {
                                        let cols = parsed.cols.unwrap_or(80).clamp(10, 500);
                                        let rows = parsed.rows.unwrap_or(24).clamp(5, 200);
                                        let _ = tx.send(TerminalCmd::Resize { cols, rows });
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                        let _ = tx.send(TerminalCmd::Close);
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
}
