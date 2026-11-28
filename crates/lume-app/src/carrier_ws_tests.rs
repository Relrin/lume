//! Tests of the WebSocket carrier: who gets in, and what the carrier carries.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use lume_session::Router;
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{WebSocketStream, client_async};

use super::*;
use crate::marks::Marks;
use crate::testing::RecordingCarrier;

const WINDOW: &str = "w-1";
const ORIGIN: &str = "http://tauri.localhost";

type Socket = WebSocketStream<TcpStream>;

fn server() -> (Arc<WsServer>, Arc<AppState>) {
    let state = AppState::new(
        Handle::current(),
        Router::new(),
        Vec::new(),
        Duration::from_secs(5),
        Arc::new(Marks::start()),
    );
    let on_open: OnOpen = Arc::new(|_, carrier| serde_json::json!({ "carrier": carrier }));
    let server = WsServer::new(Arc::clone(&state), vec![ORIGIN.to_owned()], on_open).unwrap();
    (server, state)
}

/// Connects as a page would, offering `protocols` from `origin`.
async fn connect(
    ticket: &Ticket,
    origin: Option<&str>,
    protocols: &str,
) -> Result<Socket, WsError> {
    let mut request = ticket.url.as_str().into_client_request().unwrap();
    if let Some(origin) = origin {
        request
            .headers_mut()
            .insert("Origin", origin.parse().unwrap());
    }
    if !protocols.is_empty() {
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", protocols.parse().unwrap());
    }
    let address = ticket.url.trim_start_matches("ws://").trim_end_matches('/');
    let stream = TcpStream::connect(address).await.unwrap();
    client_async(request, stream)
        .await
        .map(|(socket, _)| socket)
}

fn offered(ticket: &Ticket) -> String {
    format!("{}, {}", ticket.protocol, ticket.ticket)
}

async fn open(server: &Arc<WsServer>) -> (Socket, u32) {
    let ticket = server.ticket(WINDOW).unwrap();
    let mut socket = connect(&ticket, Some(ORIGIN), &offered(&ticket))
        .await
        .unwrap();
    let Some(Ok(Message::Text(opened))) = socket.next().await else {
        panic!("the first message is not what opening said");
    };
    let opened: serde_json::Value = serde_json::from_str(&opened).unwrap();
    let carrier = u32::try_from(opened["carrier"].as_u64().unwrap()).unwrap();
    (socket, carrier)
}

fn refused_with(result: Result<Socket, WsError>) -> u16 {
    match result {
        Err(WsError::Http(response)) => response.status().as_u16(),
        Err(error) => panic!("refused another way: {error}"),
        Ok(_) => panic!("let in"),
    }
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The next message that is not a ping or pong.
async fn next(socket: &mut Socket) -> Option<Message> {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), socket.next()).await {
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
            Ok(Some(Ok(message))) => return Some(message),
            Ok(Some(Err(_)) | None) => return None,
            Err(_) => panic!("nothing arrived"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_with_a_ticket_gets_the_carrier_and_the_core_s_frames() {
    let (server, state) = server();
    let (mut socket, carrier) = open(&server).await;
    let link = state.link_of(WINDOW).expect("the webview has a carrier");
    assert_eq!(link.id(), carrier);

    link.notify(&serde_json::json!({ "kind": "said-over-the-socket" }));
    let Some(Message::Binary(frames)) = next(&mut socket).await else {
        panic!("no frames arrived");
    };
    let text = String::from_utf8_lossy(&frames);
    assert!(text.contains("said-over-the-socket"), "{text}");
    drop(socket);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_carrier_s_socket_is_closed_as_stale() {
    let (server, state) = server();
    let (mut socket, carrier) = open(&server).await;
    // The page reloads and opens a carrier another way.
    let newer = state.open(WINDOW, RecordingCarrier::new()).await;
    assert_ne!(newer, carrier);

    socket
        .send(Message::Binary(Vec::new().into()))
        .await
        .unwrap();
    match next(&mut socket).await {
        Some(Message::Close(Some(frame))) => {
            assert_eq!(u16::from(frame.code), 4000);
            assert_eq!(frame.reason.as_str(), "stale_carrier");
        }
        other => panic!("not closed as stale: {other:?}"),
    }
    // The newer carrier is left alone.
    assert_eq!(state.link_of(WINDOW).unwrap().id(), newer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_socket_retires_the_carrier() {
    let (server, state) = server();
    let (mut socket, _) = open(&server).await;
    socket.close(None).await.unwrap();
    until("the carrier to be retired", || {
        state.link_of(WINDOW).is_none()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ticket_lets_one_connection_in() {
    let (server, _state) = server();
    let ticket = server.ticket(WINDOW).unwrap();
    let first = connect(&ticket, Some(ORIGIN), &offered(&ticket)).await;
    assert!(first.is_ok());
    let second = connect(&ticket, Some(ORIGIN), &offered(&ticket)).await;
    assert_eq!(refused_with(second), 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ticket_that_was_never_handed_out_or_has_run_out_is_refused() {
    let (server, state) = server();
    let ticket = server.ticket(WINDOW).unwrap();
    let made_up = format!("{}, ticket.{}", PROTOCOL, "00".repeat(TICKET_BYTES));
    assert_eq!(
        refused_with(connect(&ticket, Some(ORIGIN), &made_up).await),
        403
    );

    for issued in server.tickets().values_mut() {
        issued.until = Instant::now() - Duration::from_millis(1);
    }
    let late = connect(&ticket, Some(ORIGIN), &offered(&ticket)).await;
    assert_eq!(refused_with(late), 403);
    assert!(state.link_of(WINDOW).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_application_s_own_origins_get_in_and_keep_their_ticket_otherwise() {
    let (server, _state) = server();
    let ticket = server.ticket(WINDOW).unwrap();
    let plugin = connect(
        &ticket,
        Some("http://lume-plugin.localhost"),
        &offered(&ticket),
    )
    .await;
    assert_eq!(refused_with(plugin), 403);
    let nowhere = connect(&ticket, None, &offered(&ticket)).await;
    assert_eq!(refused_with(nowhere), 403);
    // A refused origin does not spend the ticket on whoever tried it.
    assert!(
        connect(&ticket, Some(ORIGIN), &offered(&ticket))
            .await
            .is_ok()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_must_ask_for_the_carrier_s_subprotocol() {
    let (server, _state) = server();
    let ticket = server.ticket(WINDOW).unwrap();
    let without = connect(&ticket, Some(ORIGIN), &ticket.ticket).await;
    assert_eq!(refused_with(without), 400);
    let none = connect(&ticket, Some(ORIGIN), "").await;
    assert_eq!(refused_with(none), 400);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_that_sends_text_loses_the_carrier() {
    let (server, state) = server();
    let (mut socket, _) = open(&server).await;
    socket.send(Message::Text("hello".into())).await.unwrap();
    match next(&mut socket).await {
        Some(Message::Close(Some(frame))) => assert_eq!(frame.code, CloseCode::Unsupported),
        other => panic!("not closed: {other:?}"),
    }
    until("the carrier to be retired", || {
        state.link_of(WINDOW).is_none()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_larger_than_a_batch_loses_the_carrier() {
    let (server, state) = server();
    let (mut socket, _) = open(&server).await;
    let large = vec![0u8; CARRIER_BATCH_MAX + 1];
    let _ = socket.send(Message::Binary(large.into())).await;
    until("the carrier to be retired", || {
        state.link_of(WINDOW).is_none()
    })
    .await;
}
