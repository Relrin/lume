//! The commands the web UI may call.
//!
//! Each is declared in the build script and granted to the windows that may call it
//! in a capability file; a command missing from either cannot be called. The functions
//! here only take arguments apart and put results together: what they do lives in the
//! state.
//!
//! A terminal window's page is not granted the commands that start, end and list
//! sessions: the sessions of its panes are the application's to start. Those three are
//! for the page of a test suite, which measures sessions of its own.

use std::sync::Arc;

use lume_proto::app::PageResult;
use lume_proto::tuning::{CREDIT_WINDOW, MAX_CONTROL_MESSAGE, MAX_HYDRATE, MAX_PAYLOAD};
use lume_session::{
    BackendId, ClientFacts, Launcher, SessionId, SpawnSpec, TermSize, default_shell,
};
use serde::{Deserialize, Serialize};
use tauri::ipc::{Channel, InvokeBody, InvokeResponseBody, Request};
use tauri::{AppHandle, Manager, State, Webview};

use crate::args::{Args, Mode};
use crate::carrier::TauriChannelCarrier;
use crate::carrier_ws::{Ticket, WsServer};
use crate::clipboard::ClipboardThread;
use crate::error::CommandError;
use crate::fonts::Fonts;
use crate::opener;
use crate::state::{AppState, Attached, Listed};

/// The request header that names the carrier a request belongs to. A request with a
/// raw body has no room for named arguments, so the id travels beside it.
const CARRIER_HEADER: &str = "lume-carrier";

type App<'a> = State<'a, Arc<AppState>>;

/// What the core knows about the webview it is hosting.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebviewInfo {
    /// `WebView2`, `WKWebView` or `WebKitGTK`.
    engine: &'static str,
    /// The engine's version as the platform reports it, if it can be read.
    version: Option<String>,
    os: &'static str,
    arch: &'static str,
    app_version: &'static str,
    /// Whether the app was started with `--probe`.
    probe: bool,
    /// The suite the app was started to run with `--harness`, if it was.
    harness: Option<&'static str>,
    /// Whether that suite may replace its reference files.
    update: bool,
}

/// The webview this platform gives the application.
fn webview_engine() -> &'static str {
    if cfg!(windows) {
        "WebView2"
    } else if cfg!(target_os = "macos") {
        "WKWebView"
    } else {
        "WebKitGTK"
    }
}

// Run beside the main thread, which the windows need while they start.
#[tauri::command(async)]
pub fn webview_info(args: State<'_, Args>) -> WebviewInfo {
    WebviewInfo {
        engine: webview_engine(),
        version: tauri::webview_version().ok(),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        app_version: env!("CARGO_PKG_VERSION"),
        probe: args.mode == Mode::Probe,
        harness: match args.mode {
            Mode::Harness(suite) => Some(suite.name()),
            Mode::Terminal | Mode::Probe => None,
        },
        update: args.update,
    }
}

/// The session host, as the page that says what the application is shows it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AboutHost {
    /// The version the host said it is when the application connected to it.
    version: String,
    /// The version of the protocol the two agreed on.
    proto: u32,
    /// Whether the host runs on its own, as opposed to inside the application.
    daemon: bool,
    connected: bool,
}

/// What the application is, for the page that says so and for a report of a fault.
///
/// Everything here is a version, or a word for a kind of thing. Nothing names the
/// machine, the user, a host, a folder or a session, so the whole of it can be put in
/// a report that is passed on.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AboutInfo {
    app_version: &'static str,
    os: &'static str,
    arch: &'static str,
    /// `WebView2`, `WKWebView` or `WebKitGTK`.
    engine: &'static str,
    /// The engine's version as the platform reports it, if it can be read.
    engine_version: Option<String>,
    /// The version of the protocol the application speaks to a session host.
    proto: u32,
    /// The session host in use, if the application has one.
    host: Option<AboutHost>,
    /// The version of the Rex server installed on this machine, if one is.
    rex_version: Option<String>,
}

/// What the application is: its version and its parts', and the version of the Rex
/// server on this machine if one is installed.
#[tauri::command]
pub async fn about_info(state: App<'_>) -> Result<AboutInfo, CommandError> {
    let host = state.locals().first().map(|local| {
        let hello = local.hello();
        AboutHost {
            version: hello.version,
            proto: hello.proto,
            daemon: local.is_daemon(),
            connected: local.is_connected(),
        }
    });
    Ok(AboutInfo {
        app_version: env!("CARGO_PKG_VERSION"),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        engine: webview_engine(),
        engine_version: tauri::webview_version().ok(),
        proto: lume_proto::PROTO_VERSION,
        host,
        rex_version: crate::rex::installed::version().await,
    })
}

/// Called once by a page when it has drawn its first output, with the steps of its start
/// on its own clock and that clock's `now`. Only the first page's account is kept; the
/// control endpoint reports it among the start's marks.
#[tauri::command]
pub fn page_marks(app: App<'_>, steps: crate::marks::PageSteps, now: f64) {
    app.marks().page_steps(&steps, now);
}

/// Called by a page whose window was kept ready and shown again, at its first frame
/// since.
#[tauri::command]
pub fn page_shown(app: App<'_>) {
    app.marks().shown_drawn();
}

/// Called by the page when its checks are finished. In probe mode the report is printed
/// and the app exits; otherwise the call does nothing.
#[tauri::command]
pub fn probe_done(report: serde_json::Value, app: AppHandle, args: State<'_, Args>) {
    if args.mode != Mode::Probe {
        return;
    }
    println!("{report}");
    let failed = report.get("ok").and_then(serde_json::Value::as_bool) == Some(false);
    app.exit(i32::from(failed));
}

/// The protocol's sizes, so the page's codec uses the core's values rather than its own.
#[derive(Serialize)]
pub struct Limits {
    max_payload: usize,
    max_control_message: usize,
    max_hydrate: usize,
    credit_window: u32,
}

/// What opening a carrier tells the page.
#[derive(Serialize)]
pub struct Opened {
    /// Names this carrier in every later request.
    carrier: u32,
    limits: Limits,
    /// The backend new sessions start on.
    default_backend: BackendId,
}

/// Opens the page's carrier: session frames arrive on `channel` from here on. Any
/// carrier the webview had before belonged to a page that is gone, and is retired.
#[tauri::command]
pub async fn carrier_open(
    webview: Webview,
    state: App<'_>,
    channel: Channel<InvokeResponseBody>,
) -> Result<Opened, CommandError> {
    let carrier = Arc::new(TauriChannelCarrier(channel));
    let opened = state.open(webview.label(), carrier).await;
    tracing::debug!(
        label = webview.label(),
        carrier = opened,
        "a page's carrier opened over the webview's channel"
    );
    Ok(opened_carrier(
        webview.app_handle(),
        &state,
        webview.label(),
        opened,
    ))
}

/// What a page is told when its carrier `carrier` has opened, whatever carries it.
pub fn opened_carrier(app: &AppHandle, state: &AppState, label: &str, carrier: u32) -> Opened {
    // A page whose code stops running is noticed, and its window brought back.
    crate::freeze::watch(app, label, carrier);
    Opened {
        carrier,
        limits: Limits {
            max_payload: MAX_PAYLOAD,
            max_control_message: MAX_CONTROL_MESSAGE,
            max_hydrate: MAX_HYDRATE,
            credit_window: CREDIT_WINDOW,
        },
        default_backend: state.default_backend(),
    }
}

/// A ticket for the page's carrier over a WebSocket, or nothing when frames are to
/// travel on the webview's channel. The page opens that carrier with it, instead of
/// calling `carrier_open`.
#[tauri::command]
pub async fn carrier_ws_ticket(webview: Webview) -> Result<Option<Ticket>, CommandError> {
    let Some(server) = webview
        .try_state::<Arc<WsServer>>()
        .map(|server| Arc::clone(&server))
    else {
        return Ok(None);
    };
    server.ticket(webview.label()).map(Some)
}

/// Takes the frames a page sends on its streams: input, size requests, facts, credit
/// and detach. The body is the frames themselves.
#[tauri::command]
pub async fn carrier_send(
    webview: Webview,
    state: App<'_>,
    request: Request<'_>,
) -> Result<(), CommandError> {
    let carrier = request
        .headers()
        .get(CARRIER_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(|| CommandError::bad_request("the request does not name its carrier"))?;
    match request.body() {
        InvokeBody::Raw(frames) => state.send(webview.label(), carrier, frames).await,
        // A webview that cannot post bytes sends them as a list of numbers instead.
        InvokeBody::Json(value) => {
            let frames: Vec<u8> = serde_json::from_value(value.clone())
                .map_err(|_| CommandError::bad_request("the body is not bytes"))?;
            state.send(webview.label(), carrier, &frames).await
        }
    }
}

/// What to start. Only the size is required.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnRequest {
    /// The program to run. Left out, it is the user's default shell.
    launcher: Option<Launcher>,
    /// The working directory. Left out, it is the user's home directory.
    cwd: Option<String>,
    #[serde(default)]
    env: Vec<(String, String)>,
    size: TermSize,
}

#[tauri::command]
pub async fn session_spawn(
    webview: Webview,
    state: App<'_>,
    carrier: u32,
    backend: BackendId,
    spec: SpawnRequest,
) -> Result<SessionId, CommandError> {
    let home = || {
        let home = webview.app_handle().path().home_dir().ok()?;
        Some(home.to_string_lossy().into_owned())
    };
    let spec = SpawnSpec {
        launcher: spec.launcher.unwrap_or_else(default_shell),
        cwd: spec.cwd.or_else(home),
        env: spec.env,
        size: spec.size,
        shell_integration: false,
        scrollback_lines: None,
    };
    state.spawn(webview.label(), carrier, &backend, spec).await
}

/// Attaches the page to a session. `stream` is the id the page chose for the
/// attachment's frames; it must be above every id the page has used on this carrier.
#[tauri::command]
pub async fn session_attach(
    webview: Webview,
    state: App<'_>,
    carrier: u32,
    backend: BackendId,
    session: SessionId,
    stream: u32,
    facts: ClientFacts,
) -> Result<Attached, CommandError> {
    state
        .attach(webview.label(), carrier, &backend, session, stream, facts)
        .await
}

#[tauri::command]
pub async fn session_kill(
    webview: Webview,
    state: App<'_>,
    carrier: u32,
    backend: BackendId,
    session: SessionId,
) -> Result<(), CommandError> {
    state
        .kill(webview.label(), carrier, &backend, session)
        .await
}

#[tauri::command]
pub async fn session_list(
    webview: Webview,
    state: App<'_>,
    carrier: u32,
) -> Result<Vec<Listed>, CommandError> {
    state.list(webview.label(), carrier).await
}

/// The text on the system clipboard, or nothing when it holds no text.
#[tauri::command]
pub async fn clipboard_read(
    clipboard: State<'_, ClipboardThread>,
) -> Result<Option<String>, CommandError> {
    clipboard.read().await
}

/// Saves the picture on the system clipboard (a screenshot) as a PNG file and gives its
/// path, or nothing when the clipboard holds no picture. A terminal pastes the path to a
/// coding agent, which takes a picture as a file. With `wsl` the path is the one a
/// distribution sees the file under (`/mnt/c/...`).
#[tauri::command]
pub async fn clipboard_image(
    clipboard: State<'_, ClipboardThread>,
    wsl: bool,
) -> Result<Option<String>, CommandError> {
    let Some(path) = clipboard.save_picture().await? else {
        return Ok(None);
    };
    let path = path.to_string_lossy().into_owned();
    if !wsl {
        return Ok(Some(path));
    }
    lume_session::wsl::windows_to_mnt(&path)
        .map(Some)
        .ok_or_else(|| CommandError::internal(format!("`{path}` cannot be reached from WSL")))
}

/// Puts text on the system clipboard.
#[tauri::command]
pub async fn clipboard_write(
    clipboard: State<'_, ClipboardThread>,
    text: String,
) -> Result<(), CommandError> {
    clipboard.write(text).await
}

/// Opens a link the user asked for, if it is of a kind that may be opened. What the
/// webview decided about the link counts for nothing here: it is checked again.
#[tauri::command]
pub async fn open_link(url: String) -> Result<(), CommandError> {
    tokio::task::spawn_blocking(move || opener::open(&url))
        .await
        .map_err(|error| CommandError::internal(error.to_string()))?
}

/// Takes the page's answer to a request the core sent it on its carrier. `id` is the
/// request's; an answer to nothing that was asked is dropped.
#[tauri::command]
pub fn page_reply(
    webview: Webview,
    state: App<'_>,
    carrier: u32,
    id: u64,
    result: PageResult,
) -> Result<(), CommandError> {
    state.answer(webview.label(), carrier, id, result.into())
}

/// The installed font families, in alphabetical order: the monospace ones, which a
/// terminal can use, or with `all` every one, for the interface.
#[tauri::command]
pub async fn font_families(
    fonts: State<'_, Fonts>,
    all: Option<bool>,
) -> Result<Vec<String>, CommandError> {
    fonts.families(all == Some(true)).await
}
