//! A carrier over a WebSocket on the loopback address, for pages that are told to use
//! one instead of the webview's channel.
//!
//! The frames are the same as on the channel, in both directions, under the same
//! credit: only what carries them differs. Frames reach the page without passing
//! through the webview's own messaging, and the page's frames reach the core without a
//! command for each batch.
//!
//! A port on the loopback address can be reached by every program on the machine, and
//! by every page in the webview, plugins' frames among them. So nobody gets in without
//! a ticket, and only the application's own page can get one: a ticket is handed out
//! by a command, which carries the page's token, and is good for one connection, for a
//! few seconds, for the webview that asked. The page offers it as a subprotocol, so it
//! never appears in an address, and the connection must come from one of the
//! application's own origins. What is refused is told no more than that.
//!
//! The webview's browser reaches no address of its own accord, loopback ones included,
//! so it is let reach this one port and no other. The port is therefore taken when the
//! application starts, before its first window, whether or not a page comes to use it.
//!
//! The first message on a connection is the core's: what opening the carrier tells the
//! page, as JSON text. Every later message is binary, in both directions. A page that
//! sends text, or a message larger than a carrier batch, loses the connection.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode, header};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use crate::carrier::{Carrier, CarrierClosed};
use crate::error::CommandError;
use crate::state::AppState;
use crate::tuning::{CARRIER_BATCH_MAX, CARRIER_HANDSHAKE_TIMEOUT, CARRIER_TICKET_LIFETIME};

/// The subprotocol a page must ask for, and the only one the core answers with.
pub const PROTOCOL: &str = "lume.carrier.v1";

/// What starts the subprotocol that carries a ticket.
const TICKET_PREFIX: &str = "ticket.";

/// How many random bytes a ticket has.
const TICKET_BYTES: usize = 32;

/// The close code that tells a page its carrier has been replaced.
const CLOSE_STALE: u16 = 4000;

/// What a page is told when it opens the carrier, as JSON. The core builds it, so that
/// it says the same as opening the channel does.
pub type OnOpen = Arc<dyn Fn(&str, u32) -> serde_json::Value + Send + Sync>;

/// Where a page connects and what it shows to get in.
#[derive(Clone, Debug, Serialize)]
pub struct Ticket {
    pub url: String,
    pub protocol: &'static str,
    pub ticket: String,
}

struct Issued {
    label: String,
    until: Instant,
}

/// The listener and the tickets it takes.
pub struct WsServer {
    state: Arc<AppState>,
    on_open: OnOpen,
    /// The origins a page of the application is served from.
    origins: Vec<String>,
    tickets: Mutex<HashMap<String, Issued>>,
    /// Where the listener is.
    bound: SocketAddr,
}

/// The port the application's carrier listens on, once it does: the webview's browser
/// is let reach that port, and no other address (see `window::browser_args`).
static LISTENING: OnceLock<u16> = OnceLock::new();

/// The port of the application's WebSocket carrier, if it has one.
pub fn listening_port() -> Option<u16> {
    LISTENING.get().copied()
}

impl WsServer {
    /// Starts listening. This happens before any window is made, since the webview's
    /// browser is started knowing the one port it may reach.
    pub fn new(
        state: Arc<AppState>,
        origins: Vec<String>,
        on_open: OnOpen,
    ) -> std::io::Result<Arc<Self>> {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let bound = listener.local_addr()?;
        let _ = LISTENING.set(bound.port());
        tracing::info!(address = %bound, "the WebSocket carrier listens");
        let server = Arc::new(Self {
            state,
            on_open,
            origins,
            tickets: Mutex::new(HashMap::new()),
            bound,
        });
        let serving = Arc::clone(&server);
        server.state.runtime().spawn(async move {
            match TcpListener::from_std(listener) {
                Ok(listener) => serving.serve(listener).await,
                Err(error) => tracing::error!(%error, "the WebSocket carrier cannot listen"),
            }
        });
        Ok(server)
    }

    /// The origins of the application's pages on this platform, as the webview sends
    /// them: the bundled page's, and the development server's when there is one.
    pub fn app_origins() -> Vec<String> {
        let mut origins = vec![
            "http://tauri.localhost".to_owned(),
            "https://tauri.localhost".to_owned(),
            "tauri://localhost".to_owned(),
        ];
        if cfg!(not(feature = "custom-protocol")) {
            origins.push("http://localhost:1420".to_owned());
        }
        origins
    }

    /// A ticket for the webview called `label`.
    pub fn ticket(&self, label: &str) -> Result<Ticket, CommandError> {
        let address = self.bound;
        let mut bytes = [0u8; TICKET_BYTES];
        getrandom::fill(&mut bytes)
            .map_err(|_| CommandError::internal("no random bytes for a ticket"))?;
        let ticket = hex(&bytes);
        let now = Instant::now();
        let mut tickets = self.tickets();
        tickets.retain(|_, issued| issued.until > now);
        tickets.insert(
            ticket.clone(),
            Issued {
                label: label.to_owned(),
                until: now + CARRIER_TICKET_LIFETIME,
            },
        );
        Ok(Ticket {
            url: format!("ws://{address}/"),
            protocol: PROTOCOL,
            ticket: format!("{TICKET_PREFIX}{ticket}"),
        })
    }

    fn tickets(&self) -> std::sync::MutexGuard<'_, HashMap<String, Issued>> {
        self.tickets.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a ticket out, if it is one that was handed out and is still good: a
    /// ticket lets one connection in.
    fn redeem(&self, ticket: &str) -> Option<String> {
        let issued = self.tickets().remove(ticket)?;
        (issued.until > Instant::now()).then_some(issued.label)
    }

    async fn serve(self: Arc<Self>, listener: TcpListener) {
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::warn!(%error, "the WebSocket carrier could not take a connection");
                    continue;
                }
            };
            if !peer.ip().is_loopback() {
                continue;
            }
            let _ = stream.set_nodelay(true);
            let server = Arc::clone(&self);
            self.state.runtime().spawn(server.connection(stream));
        }
    }

    /// Checks what a connection asks for and, if it shows a good ticket, gives it the
    /// webview's carrier until it closes.
    async fn connection(self: Arc<Self>, stream: TcpStream) {
        let mut admitted = None;
        // The handshake's refusal is a whole response: that is the library's shape.
        #[allow(clippy::result_large_err)]
        let check = |request: &Request, mut response: Response| match self.admit(request) {
            Ok(label) => {
                admitted = Some(label);
                response.headers_mut().insert(
                    header::SEC_WEBSOCKET_PROTOCOL,
                    HeaderValue::from_static(PROTOCOL),
                );
                Ok(response)
            }
            Err(status) => Err(refusal(status)),
        };
        let config = WebSocketConfig::default()
            .max_message_size(Some(CARRIER_BATCH_MAX))
            .max_frame_size(Some(CARRIER_BATCH_MAX));
        let shaken = tokio::time::timeout(
            CARRIER_HANDSHAKE_TIMEOUT,
            tokio_tungstenite::accept_hdr_async_with_config(stream, check, Some(config)),
        )
        .await;
        let socket = match shaken {
            Ok(Ok(socket)) => socket,
            Ok(Err(error)) => {
                tracing::debug!(%error, "a WebSocket carrier connection was refused");
                return;
            }
            Err(_) => return,
        };
        let Some(label) = admitted else { return };
        let (mut sink, mut source) = socket.split();

        let (outgoing, mut frames) = mpsc::unbounded_channel();
        let carrier = self.state.open(&label, Arc::new(WsCarrier(outgoing))).await;
        tracing::debug!(label, carrier, "a page's carrier opened over the WebSocket");
        let opened = (self.on_open)(&label, carrier).to_string();
        // What the page is told goes ahead of any frame.
        if sink.send(Message::Text(opened.into())).await.is_err() {
            self.state.retire_carrier(&label, carrier);
            return;
        }
        let (close, mut closing) = mpsc::unbounded_channel::<CloseFrame>();
        let writer = self.state.runtime().spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    frame = closing.recv() => {
                        let _ = sink.send(Message::Close(frame)).await;
                        break;
                    }
                    batch = frames.recv() => match batch {
                        Some(batch) => {
                            if sink.send(Message::Binary(batch.into())).await.is_err() {
                                break;
                            }
                        }
                        // The link let go of its carrier: it was retired, so the
                        // page is told its carrier has been replaced.
                        None => {
                            let _ = sink.send(Message::Close(Some(stale()))).await;
                            break;
                        }
                    },
                }
            }
            let _ = sink.close().await;
        });

        while let Some(message) = source.next().await {
            match message {
                Ok(Message::Binary(frames)) => {
                    if let Err(error) = self.state.send(&label, carrier, &frames).await {
                        if error.code == "stale_carrier" || error.code == "no_carrier" {
                            let _ = close.send(stale());
                            break;
                        }
                        // The page logs what the channel's command returns; here the
                        // core does, and the page's later frames still go.
                        tracing::debug!(%error, label, "frames from a page were refused");
                    }
                }
                Ok(Message::Text(_)) => {
                    tracing::debug!(label, "a page sent text on its WebSocket carrier");
                    let _ = close.send(CloseFrame {
                        code: CloseCode::Unsupported,
                        reason: "binary only".into(),
                    });
                    break;
                }
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
            }
        }
        drop(close);
        self.state.retire_carrier(&label, carrier);
        // Whatever the writer still has goes, or the socket is gone already.
        let _ = writer.await;
    }

    /// The webview a handshake's ticket was handed to, or why it may not come in.
    fn admit(&self, request: &Request) -> Result<String, StatusCode> {
        let origin = request
            .headers()
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok());
        if !origin.is_some_and(|origin| self.origins.iter().any(|known| known == origin)) {
            return Err(StatusCode::FORBIDDEN);
        }
        let mut spoken = false;
        let mut ticket = None;
        for value in request.headers().get_all(header::SEC_WEBSOCKET_PROTOCOL) {
            let Ok(value) = value.to_str() else { continue };
            for offered in value.split(',').map(str::trim) {
                if offered == PROTOCOL {
                    spoken = true;
                } else if let Some(offered) = offered.strip_prefix(TICKET_PREFIX) {
                    ticket = Some(offered);
                }
            }
        }
        if !spoken {
            return Err(StatusCode::BAD_REQUEST);
        }
        ticket
            .and_then(|ticket| self.redeem(ticket))
            .ok_or(StatusCode::FORBIDDEN)
    }
}

/// What closes the socket of a carrier that a newer one has replaced.
fn stale() -> CloseFrame {
    CloseFrame {
        code: CloseCode::from(CLOSE_STALE),
        reason: "stale_carrier".into(),
    }
}

fn refusal(status: StatusCode) -> ErrorResponse {
    let mut response = ErrorResponse::new(None);
    *response.status_mut() = status;
    response
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// The core's end of one page's WebSocket: batches wait here for the socket's writer.
/// What waits is bounded by the credit the page handed out, as on the channel.
struct WsCarrier(mpsc::UnboundedSender<Vec<u8>>);

impl Carrier for WsCarrier {
    fn deliver(&self, frames: Vec<u8>) -> Result<(), CarrierClosed> {
        self.0.send(frames).map_err(|_| CarrierClosed)
    }
}

#[cfg(test)]
#[path = "carrier_ws_tests.rs"]
mod tests;
