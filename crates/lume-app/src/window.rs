//! The application's windows.
//!
//! A window is described in the configuration file but opened here, because what it
//! shows depends on how the application was started, and because the handler that keeps
//! its title can only be given to a window that does not exist yet.
//!
//! A window that shows terminals is one window of the layout, and is labelled after it:
//! the layout's window `w3` is the webview window `w-3`. The commands a terminal's page
//! may call are granted to every label of that form. The window that only reports on
//! the webview, or runs a test suite, has a label of its own and is granted less.
//!
//! The layout says which windows there are, and the windows here follow it: one is
//! opened when the layout gains a window and closed when it loses one. In the other
//! direction a window tells the layout where it is on the desktop, a moment after it
//! was last moved, so that it can be opened in the same place another day.
//!
//! A window is drawn with the system's title bar or without one. Without, the page
//! draws the bar itself and asks for what a title bar does: moving the window, and
//! the three controls at its end.
//!
//! The settings have a window of their own. It is no part of the layout: it shows no
//! terminal, it is not kept with a workspace, and there is at most one. It is opened
//! when asked for, brought forward when asked for again, and goes when the last window
//! that shows terminals does.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use lume_config::WindowCorners;
use lume_layout::{Bounds, Intent, WindowId};
use serde::Serialize;
use serde_json::json;
use tauri::{
    App, AppHandle, Manager, PhysicalPosition, PhysicalSize, UserAttentionType, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder,
};

use crate::args::Mode;
use crate::bounds::{Reading, Screen, clamp_bounds, merge_bounds};
use crate::configsvc::ConfigService;
use crate::control::Shell;
use crate::state::AppState;
use crate::tuning::{
    BOUNDS_DEBOUNCE, HIDDEN_VIEW_VARIABLE, SETTINGS_SECTION_MAX_BYTES, SETTINGS_WINDOW_MIN_SIZE,
    SETTINGS_WINDOW_SIZE, TITLE_MAX_BYTES, asked_limit, asked_webview_folder,
};

/// The label of the window that shows no terminals: the webview report, or a test
/// suite.
pub const LABEL: &str = "main";

/// The label of the window that shows the settings.
pub const SETTINGS_LABEL: &str = "settings";

/// The page the settings window shows.
const SETTINGS_PAGE: &str = "settings.html";

/// The settings window's title.
const SETTINGS_TITLE: &str = "Settings";

/// What the label of a window of the layout begins with.
const LAYOUT_LABEL_PREFIX: &str = "w-";

/// The label of the webview window that shows a window of the layout.
pub fn label_of(window: WindowId) -> String {
    format!("{LAYOUT_LABEL_PREFIX}{}", window.get())
}

/// The window of the layout a webview window shows, if its label is one of a layout's
/// window.
pub fn window_of(label: &str) -> Option<WindowId> {
    let number: u32 = label.strip_prefix(LAYOUT_LABEL_PREFIX)?.parse().ok()?;
    let window = WindowId::new(number);
    // One spelling for each window: no sign, no leading zeros.
    (label_of(window) == label).then_some(window)
}

/// Whether a window with this label has a page that draws its own title bar when the
/// system does not: a window of the layout, or the settings window.
pub fn has_own_bar(label: &str) -> bool {
    label == SETTINGS_LABEL || window_of(label).is_some()
}

/// The section of the settings a request names, if it could be one: a short word of
/// lower-case letters, digits and hyphens, or a plugin's page, as `plugin:acme.tools`.
/// It becomes part of the page's address, so nothing else is let through.
pub fn settings_section(asked: Option<&str>) -> Option<&str> {
    asked.filter(|section| {
        section.starts_with(|first: char| first.is_ascii_lowercase())
            && section.len() <= SETTINGS_SECTION_MAX_BYTES
            && !section.contains("..")
            && section.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'-' | b'.' | b':')
            })
    })
}

/// The address of the settings page, opened at a section if one is named.
fn settings_address(section: Option<&str>) -> String {
    match settings_section(section) {
        Some(section) => format!("{SETTINGS_PAGE}#{section}"),
        None => SETTINGS_PAGE.to_owned(),
    }
}

/// Where a window of `size` goes to be in the middle of `area`: its top left corner.
/// A window larger than the area starts at the area's own corner, so its title bar can
/// be reached.
fn centred(area: (i32, i32, u32, u32), size: (u32, u32)) -> (i32, i32) {
    let (left, top, width, height) = area;
    let spare = |room: u32, taken: u32| i32::try_from(room.saturating_sub(taken) / 2).unwrap_or(0);
    (left + spare(width, size.0), top + spare(height, size.1))
}

/// Whether closing a window waits for its page to ask the user first.
///
/// It does when the configuration says closing a window always asks, something still
/// runs in the window, there is a page to do the asking, and the user has not said yes
/// already. A window whose page is gone closes: nothing could ask, and a window that
/// cannot be closed is worse than a question that was not put.
pub fn close_asks(always: bool, running: bool, page: bool, confirmed: bool) -> bool {
    always && running && page && !confirmed
}

/// The window's title when the page has none worth showing.
const DEFAULT_TITLE: &str = "Lume";

/// The page a harness run shows in place of the terminal.
const HARNESS_PAGE: &str = "harness.html";

/// The window the configuration file describes, which every window starts from.
fn described(app: &AppHandle) -> Result<tauri::utils::config::WindowConfig, String> {
    app.config()
        .app
        .windows
        .first()
        .cloned()
        .ok_or_else(|| "the configuration describes no window".to_owned())
}

/// What the webview's browser is started with, on Windows; the other systems' webviews
/// take no such arguments.
///
/// The webview never needs the network: the application's pages are its own files, and
/// everything that goes out (a plugin's requests among it) goes through the
/// application. Plugins' pages run in the same webview, held by their sandbox and their
/// policy to their own files; but a browser may still open a connection on its own
/// account before such a policy turns a request down (to be ready for a page it expects
/// to load). So every connection the browser would make goes to a proxy that is not
/// there, loopback addresses included: nothing reaches another machine or a program on
/// this one, and no name is looked up. While the page comes from the development
/// server, that server alone is reached directly; and when the pages' frames travel on
/// a WebSocket, its port on the loopback address is reached directly too. That port
/// lets in only the application's own pages, with a ticket.
///
/// The first part keeps what the webview is otherwise started with: no mini menu over
/// selected text, no PDF viewer of its own, no SmartScreen lookups of addresses.
///
/// A test of a debug build may also have the browser open its debugging port (see
/// [`crate::tuning::WEBVIEW_FOLDER_VARIABLE`]).
pub fn browser_args() -> String {
    let mut args = String::from(
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,\
         LoadingPredictorUseLocalPredictions,NavigationPredictor \
         --proxy-server=http://127.0.0.1:9",
    );
    let bypass = if tauri::is_dev() {
        "--proxy-bypass-list=<-loopback>;localhost:1420;127.0.0.1:1420"
    } else {
        "--proxy-bypass-list=<-loopback>"
    };
    args.push(' ');
    args.push_str(bypass);
    if let Some(port) = crate::carrier_ws::listening_port() {
        args.push_str(&format!(";127.0.0.1:{port}"));
    }
    if asked_webview_folder().is_some() {
        args.push_str(" --remote-debugging-port=0");
    }
    args
}

/// Has a window's webview start as every webview of the application does: with
/// [`browser_args`], and with its data in the folder a test named, if one did. The
/// webviews share one browser, which takes no webview that asks for another start.
fn started_alike(
    builder: WebviewWindowBuilder<'_, tauri::Wry, AppHandle>,
) -> WebviewWindowBuilder<'_, tauri::Wry, AppHandle> {
    let builder = builder.additional_browser_args(&browser_args());
    match asked_webview_folder() {
        Some(folder) => builder.data_directory(folder),
        None => builder,
    }
}

/// Keeps a window's title the title of its page. The page names its document after
/// the terminal's title, and a program in the terminal chooses that title, so it is
/// checked here as well as in the page.
fn follow_title(window: WebviewWindow, title: String) {
    if let Err(error) = window.set_title(&window_title(&title)) {
        tracing::debug!(%error, "the window's title could not be set");
    }
}

/// Opens the window that shows no terminals: the one that reports on the webview, or
/// runs a test suite.
pub fn open(app: &App, mode: Mode) -> Result<WebviewWindow, Box<dyn std::error::Error>> {
    let mut described = described(app.handle())?;
    if matches!(mode, Mode::Harness(_)) {
        described.url = WebviewUrl::App(HARNESS_PAGE.into());
    }
    let window = started_alike(WebviewWindowBuilder::from_config(app.handle(), &described)?)
        .on_document_title_changed(follow_title)
        .build()?;
    Ok(window)
}

/// What a window is doing, as its page is told: the page draws the window's controls
/// when the system does not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WindowState {
    pub maximised: bool,
    pub fullscreen: bool,
    pub focused: bool,
}

/// What one of a window's controls does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Minimise,
    /// Fills the screen, or goes back to the size it had.
    Maximise,
    Close,
}

impl Control {
    /// The control a page names.
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "minimise" => Some(Control::Minimise),
            "maximise" => Some(Control::Maximise),
            "close" => Some(Control::Close),
            _ => None,
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a window is doing now.
pub fn state_of(window: &WebviewWindow) -> WindowState {
    WindowState {
        maximised: window.is_maximized().unwrap_or(false),
        fullscreen: window.is_fullscreen().unwrap_or(false),
        focused: window.is_focused().unwrap_or(false),
    }
}

/// Does what one of a window's controls does.
pub fn control(window: &WebviewWindow, control: Control) -> tauri::Result<()> {
    match control {
        Control::Minimise => window.minimize(),
        Control::Maximise if window.is_maximized()? => window.unmaximize(),
        Control::Maximise => window.maximize(),
        // Asked, not forced: the application decides what closing this window means.
        Control::Close => window.close(),
    }
}

/// The application's windows: opening and closing the ones the layout names, and
/// telling the layout and the pages what the windows do.
pub struct WindowShell {
    app: AppHandle,
    state: Arc<AppState>,
    config: Arc<ConfigService>,
    /// Counts the times each window was moved or resized. A window's place is kept
    /// once it has stopped changing: when the count has not gone up for a while.
    moved: Mutex<HashMap<String, u64>>,
    /// What each window's page was last told the window is doing.
    told: Mutex<HashMap<String, WindowState>>,
    /// The windows whose closing the user has agreed to, each until it next closes.
    confirmed: Mutex<HashSet<String>>,
}

impl WindowShell {
    pub fn new(app: AppHandle, state: Arc<AppState>, config: Arc<ConfigService>) -> Arc<Self> {
        Arc::new(Self {
            app,
            state,
            config,
            moved: Mutex::new(HashMap::new()),
            told: Mutex::new(HashMap::new()),
            confirmed: Mutex::new(HashSet::new()),
        })
    }

    /// The window the user is working in: the one that has the keyboard, else the one
    /// the layout says last had it, else any.
    fn front(&self) -> Option<WebviewWindow> {
        // The settings window is not one the user works in.
        let windows: HashMap<String, WebviewWindow> = self
            .app
            .webview_windows()
            .into_iter()
            .filter(|(label, _)| window_of(label).is_some())
            .collect();
        let focused = windows
            .values()
            .find(|window| window.is_focused().unwrap_or(false));
        let last = || {
            let window = self.state.panes()?.focused_window()?;
            windows.get(&label_of(window))
        };
        focused
            .or_else(last)
            .or_else(|| windows.values().next())
            .cloned()
    }

    /// The screens there are, the main one first.
    fn screens(&self) -> Vec<Screen> {
        let main = self.app.primary_monitor().ok().flatten();
        let mut monitors = self.app.available_monitors().unwrap_or_default();
        if let Some(main) = &main {
            monitors.sort_by_key(|monitor| monitor.position() != main.position());
        }
        monitors
            .iter()
            .map(|monitor| {
                let area = monitor.work_area();
                Screen {
                    x: area.position.x,
                    y: area.position.y,
                    width: area.size.width,
                    height: area.size.height,
                    scale: monitor.scale_factor(),
                }
            })
            .collect()
    }

    /// Gives a window that is being made the title bar the configuration asks for.
    fn with_title_bar<'a>(
        &self,
        builder: WebviewWindowBuilder<'a, tauri::Wry, AppHandle>,
    ) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
        let custom = self.config.title_bar_custom();
        // A Mac keeps its three buttons and lays them over the page's own bar; elsewhere
        // a window without the system's bar has no frame at all.
        #[cfg(target_os = "macos")]
        let builder = if custom {
            builder
                .title_bar_style(tauri::TitleBarStyle::Overlay)
                .hidden_title(true)
        } else {
            builder
        };
        #[cfg(not(target_os = "macos"))]
        let builder = builder.decorations(!custom);
        builder
    }

    /// Opens the settings window at a section, in the middle of the screen the window
    /// that asked is on.
    fn build_settings(
        &self,
        section: Option<&str>,
        from: Option<WindowId>,
    ) -> Result<WebviewWindow, Box<dyn std::error::Error>> {
        let mut described = described(&self.app)?;
        described.label = SETTINGS_LABEL.to_owned();
        described.title = SETTINGS_TITLE.to_owned();
        described.url = WebviewUrl::App(settings_address(section).into());
        described.width = f64::from(SETTINGS_WINDOW_SIZE.0);
        described.height = f64::from(SETTINGS_WINDOW_SIZE.1);
        described.min_width = Some(f64::from(SETTINGS_WINDOW_MIN_SIZE.0));
        described.min_height = Some(f64::from(SETTINGS_WINDOW_MIN_SIZE.1));
        // Shown once it is where it belongs, so it is not seen to jump there.
        let builder =
            started_alike(WebviewWindowBuilder::from_config(&self.app, &described)?).visible(false);
        let opened = self.with_title_bar(builder).build()?;
        set_corners(&opened, self.config.current().config.window.corners);

        let beside = from.and_then(|window| self.app.get_webview_window(&label_of(window)));
        let screen = beside
            .and_then(|window| window.current_monitor().ok().flatten())
            .or_else(|| opened.current_monitor().ok().flatten());
        if let Some(screen) = screen {
            let area = screen.work_area();
            let size = opened.outer_size()?;
            let (x, y) = centred(
                (
                    area.position.x,
                    area.position.y,
                    area.size.width,
                    area.size.height,
                ),
                (size.width, size.height),
            );
            opened.set_position(PhysicalPosition::new(x, y))?;
        }
        opened.show()?;
        opened.set_focus()?;
        Ok(opened)
    }

    /// Closes the settings window if no window that shows terminals is left but the
    /// one called `closing`, which is on its way out. Without this the application
    /// would go on with nothing but its settings to show.
    pub fn close_settings_with(&self, closing: &str) {
        if window_of(closing).is_none() {
            return;
        }
        let others = self
            .layout_windows()
            .into_iter()
            .any(|label| label != closing);
        if !others {
            self.close_window(SETTINGS_LABEL);
        }
    }

    /// Notes that the user agreed to the closing of a window.
    pub fn confirm_close(&self, label: &str) {
        lock(&self.confirmed).insert(label.to_owned());
    }

    /// Whether the user agreed to the closing of a window. Asking uses the agreement
    /// up: it holds for the one closing it was given for.
    pub fn take_confirmed(&self, label: &str) -> bool {
        lock(&self.confirmed).remove(label)
    }

    fn build(
        &self,
        window: WindowId,
        bounds: Option<Bounds>,
    ) -> Result<WebviewWindow, Box<dyn std::error::Error>> {
        let mut described = described(&self.app)?;
        described.label = label_of(window);
        let restore = self.config.current().config.window.restore_bounds;
        let screens = self.screens();
        let placement = bounds
            .filter(|_| restore)
            .and_then(|bounds| clamp_bounds(&bounds, &screens));
        // Making the webview takes a while. A window that can be put where it belongs
        // as it is made is shown at once, filled with the theme's colour, so that it is
        // there while the webview starts; one that cannot is shown once it is placed,
        // so that it is not seen to jump there.
        let early = early_place(placement.as_ref(), &screens);
        let mut builder = started_alike(WebviewWindowBuilder::from_config(&self.app, &described)?)
            .on_document_title_changed(follow_title);
        // Read by the page where it lets go of a view that is out of sight.
        if let Some(limit) = asked_limit(HIDDEN_VIEW_VARIABLE) {
            builder = builder.initialization_script(format!(
                "window.__lumeHiddenViewMs = {};",
                limit.as_millis()
            ));
        }
        if let Some(color) = self.config.surface_color() {
            builder =
                builder.background_color(tauri::window::Color(color.r, color.g, color.b, 255));
        }
        builder = match early {
            Some(Early::Default) => builder.visible(true),
            Some(Early::At {
                x,
                y,
                width,
                height,
                maximised,
            }) => builder
                .position(x, y)
                .inner_size(width, height)
                .maximized(maximised)
                .visible(true),
            None => builder.visible(false),
        };
        let opened = self.with_title_bar(builder).build()?;
        set_corners(&opened, self.config.current().config.window.corners);
        if early.is_some() {
            opened.set_focus()?;
            return Ok(opened);
        }

        if let Some(placement) = placement {
            opened.set_size(PhysicalSize::new(placement.width, placement.height))?;
            opened.set_position(PhysicalPosition::new(placement.x, placement.y))?;
            if placement.maximised {
                opened.maximize()?;
            }
            if placement.fullscreen {
                opened.set_fullscreen(true)?;
            }
        }
        opened.show()?;
        opened.set_focus()?;
        Ok(opened)
    }

    /// What a window says of where it is.
    fn read(window: &WebviewWindow) -> tauri::Result<Reading> {
        let position = window.outer_position()?;
        let size = window.inner_size()?;
        Ok(Reading {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
            scale: window.scale_factor()?,
            maximised: window.is_maximized()?,
            fullscreen: window.is_fullscreen()?,
            minimised: window.is_minimized()?,
        })
    }

    /// The place to keep for a window, if it differs from the one that is kept.
    fn place_to_keep(&self, label: &str) -> Option<(WindowId, Bounds)> {
        let window = window_of(label)?;
        let webview = self.app.get_webview_window(label)?;
        let panes = self.state.panes()?;
        let kept = panes.workspace().window(window)?.bounds;
        let reading = match Self::read(&webview) {
            Ok(reading) => reading,
            Err(error) => {
                tracing::debug!(%error, label, "a window did not say where it is");
                return None;
            }
        };
        let bounds = merge_bounds(kept, &reading)?;
        (Some(bounds) != kept).then_some((window, bounds))
    }

    /// Notes that a window was moved or resized. Where it is now is kept with the
    /// layout once it has been left alone for a moment.
    pub fn moved(self: &Arc<Self>, label: &str) {
        if window_of(label).is_none() {
            return;
        }
        let turn = {
            let mut moved = lock(&self.moved);
            let turn = moved.entry(label.to_owned()).or_insert(0);
            *turn += 1;
            *turn
        };
        let shell = Arc::clone(self);
        let label = label.to_owned();
        self.state.runtime().spawn(async move {
            tokio::time::sleep(BOUNDS_DEBOUNCE).await;
            if lock(&shell.moved).get(&label).copied() != Some(turn) {
                return;
            }
            let Some((window, bounds)) = shell.place_to_keep(&label) else {
                return;
            };
            if let Some(panes) = shell.state.panes() {
                let _ = panes
                    .apply_core(Intent::WindowBounds { window, bounds })
                    .await;
            }
        });
    }

    /// Keeps where a window is now, at once: it is about to close. Call from the
    /// thread the windows live on.
    pub fn keep_place(&self, label: &str) {
        let Some((window, bounds)) = self.place_to_keep(label) else {
            return;
        };
        if let Some(panes) = self.state.panes() {
            // Recording a place starts nothing and waits for nothing.
            let _ = tauri::async_runtime::block_on(
                panes.apply_core(Intent::WindowBounds { window, bounds }),
            );
        }
    }

    /// Tells a window's page what the window is doing, if that has changed since the
    /// page was last told.
    pub fn tell_state(&self, label: &str) {
        if !has_own_bar(label) {
            return;
        }
        let Some(window) = self.app.get_webview_window(label) else {
            return;
        };
        let now = state_of(&window);
        if lock(&self.told).insert(label.to_owned(), now) == Some(now) {
            return;
        }
        if let Some(page) = self.state.page_of(label) {
            page.notify(&json!({
                "type": "window_state",
                "maximised": now.maximised,
                "fullscreen": now.fullscreen,
                "focused": now.focused,
            }));
        }
    }

    /// Forgets what was kept about a window that is gone.
    pub fn forget(&self, label: &str) {
        lock(&self.moved).remove(label);
        lock(&self.told).remove(label);
        lock(&self.confirmed).remove(label);
    }

    /// Whether a window's page is expected to answer at once: the window is there, on
    /// show and not minimised, and nobody has stopped its code to look at it. A webview
    /// may hold back the page of a window that is not seen.
    pub fn page_expected_to_answer(&self, label: &str) -> bool {
        let Some(window) = self.app.get_webview_window(label) else {
            return false;
        };
        #[cfg(debug_assertions)]
        if window.is_devtools_open() {
            return false;
        }
        window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true)
    }

    /// Ends a window's page, which has stopped answering, and loads it afresh. Its code
    /// cannot be stopped from within, and a webview does not load a page whose process
    /// does not answer: the process that runs the page is ended first, and the page is
    /// loaded in another.
    pub fn restart_page(&self, label: &str) {
        let Some(window) = self.app.get_webview_window(label) else {
            return;
        };
        // The page is loaded again from the windows' own turn, never from inside a call
        // the webview is making.
        let reloading = window.clone();
        let reload = move || {
            if let Err(error) = reloading.reload() {
                tracing::warn!(%error, "a page that stopped answering could not be loaded again");
            }
        };
        if let Err(error) = window.with_webview(move |webview| end_page(webview, reload)) {
            tracing::warn!(%error, label, "a page that stopped answering could not be ended");
        }
    }
}

/// Ends the process of a webview's page, then has `reload` load the page in a new one.
/// WebView2 does not load a page whose process does not answer when it is asked to: the
/// process that runs the window's own page, not one of its frames', is found and ended
/// first. Called on the thread the windows live on.
#[cfg(windows)]
fn end_page(webview: tauri::webview::PlatformWebview, reload: impl FnOnce() + 'static) {
    use webview2_com::GetProcessExtendedInfosCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_20, ICoreWebView2Environment13,
    };
    use windows_core::Interface as _;

    // SAFETY: every WebView2 call here is made on the thread the windows live on, which
    // is the one WebView2 was started on, with interfaces it handed out; what a call
    // writes to outlives it.
    let main_frame = unsafe { webview.controller().CoreWebView2() }
        .ok()
        .and_then(|core| core.cast::<ICoreWebView2_20>().ok())
        .and_then(|core| {
            let mut id = 0;
            // SAFETY: as above.
            unsafe { core.FrameId(&mut id) }.ok().map(|()| id)
        });
    let environment = webview
        .environment()
        .cast::<ICoreWebView2Environment13>()
        .ok();
    // A runtime too old to say which process runs what can only be asked to load it.
    let (Some(main_frame), Some(environment)) = (main_frame, environment) else {
        reload();
        return;
    };
    let reload = std::rc::Rc::new(std::cell::Cell::new(Some(reload)));
    let answered = std::rc::Rc::clone(&reload);
    tracing::debug!(
        main_frame,
        "asking which process runs a page that stopped answering"
    );
    let handler =
        GetProcessExtendedInfosCompletedHandler::create(Box::new(move |result, infos| {
            if let (Ok(()), Some(infos)) = (result, infos)
                && let Some(process) = renderer_of(&infos, main_frame)
            {
                tracing::debug!(
                    process,
                    "ending the process of a page that stopped answering"
                );
                end_process(process);
            }
            if let Some(reload) = answered.take() {
                tracing::debug!("loading a page that stopped answering again");
                reload();
            }
            Ok(())
        }));
    // SAFETY: as above.
    if unsafe { environment.GetProcessExtendedInfos(&handler) }.is_err()
        && let Some(reload) = reload.take()
    {
        reload();
    }
}

/// The process that runs the frame `frame`, among a WebView2's.
#[cfg(windows)]
fn renderer_of(
    infos: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2ProcessExtendedInfoCollection,
    frame: u32,
) -> Option<u32> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_KIND, COREWEBVIEW2_PROCESS_KIND_RENDERER, ICoreWebView2FrameInfo2,
    };
    use windows_core::{BOOL, Interface as _};

    // SAFETY: every call is made on the thread the windows live on, with interfaces
    // WebView2 handed out, and the values they write to outlive the calls.
    unsafe {
        let mut count = 0;
        infos.Count(&mut count).ok()?;
        for index in 0..count {
            let info = infos.GetValueAtIndex(index).ok()?;
            let process = info.ProcessInfo().ok()?;
            let mut kind = COREWEBVIEW2_PROCESS_KIND::default();
            process.Kind(&mut kind).ok()?;
            if kind != COREWEBVIEW2_PROCESS_KIND_RENDERER {
                continue;
            }
            // The iterator does not keep its collection: the collection is kept here for
            // as long as the iterator is used, or what it reads has been freed.
            let collection = info.AssociatedFrameInfos().ok()?;
            let frames = collection.GetIterator().ok()?;
            loop {
                let mut has = BOOL::default();
                frames.HasCurrent(&mut has).ok()?;
                if !has.as_bool() {
                    break;
                }
                let current = frames.GetCurrent().ok()?;
                if let Ok(current) = current.cast::<ICoreWebView2FrameInfo2>() {
                    let mut id = 0;
                    if current.FrameId(&mut id).is_ok() && id == frame {
                        let mut pid = 0;
                        process.ProcessId(&mut pid).ok()?;
                        return u32::try_from(pid).ok();
                    }
                }
                let mut moved = BOOL::default();
                frames.MoveNext(&mut moved).ok()?;
            }
        }
    }
    None
}

/// Ends a process, and waits a moment for it to be gone.
#[cfg(windows)]
fn end_process(id: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    /// How long the process is given to be gone before the page is loaded again.
    const GONE_WAIT_MS: u32 = 2000;

    // SAFETY: takes no pointers; a null handle is checked for before it is used.
    let process = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, id) };
    if process.is_null() {
        tracing::warn!(
            id,
            "the process of a page that stopped answering could not be opened"
        );
        return;
    }
    // SAFETY: `process` is a handle this opened with the rights these calls need, and
    // it is closed once, last.
    unsafe {
        if TerminateProcess(process, 1) != 0 {
            WaitForSingleObject(process, GONE_WAIT_MS);
        }
        CloseHandle(process);
    }
}

/// Ends the process of a webview's page, then has `reload` load the page in a new one.
/// Called on the thread the windows live on.
#[cfg(target_os = "linux")]
fn end_page(webview: tauri::webview::PlatformWebview, reload: impl FnOnce() + 'static) {
    use webkit2gtk::WebViewExt as _;
    webview.inner().terminate_web_process();
    reload();
}

/// Ends the process of a webview's page. The webview says that it ended, and Tauri loads
/// the page again in a new one; `reload` is for a webview that cannot end it. Called on
/// the thread the windows live on.
#[cfg(target_os = "macos")]
fn end_page(webview: tauri::webview::PlatformWebview, reload: impl FnOnce() + 'static) {
    use objc2::runtime::AnyObject;
    use objc2::{msg_send, sel};

    // SAFETY: on the thread the windows live on, where this is called, the pointer is
    // the window's `WKWebView`, which lives as long as its window does.
    let Some(view) = (unsafe { webview.inner().cast::<AnyObject>().as_ref() }) else {
        reload();
        return;
    };
    // Ending the process is not part of WebKit's published interface, so whether the
    // webview has it is asked first.
    let end = sel!(_killWebContentProcess);
    // SAFETY: `respondsToSelector:` is `NSObject`'s, takes a selector and returns a BOOL.
    let can_end: bool = unsafe { msg_send![view, respondsToSelector: end] };
    if can_end {
        // SAFETY: the webview answers the selector, which takes nothing and returns
        // nothing.
        let () = unsafe { msg_send![view, _killWebContentProcess] };
    } else {
        reload();
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn end_page(_webview: tauri::webview::PlatformWebview, reload: impl FnOnce() + 'static) {
    reload();
}

impl Shell for WindowShell {
    fn inspect(&self, window: WindowId) -> bool {
        #[cfg(debug_assertions)]
        if let Some(webview) = self.app.get_webview_window(&label_of(window)) {
            webview.open_devtools();
            return true;
        }
        let _ = window;
        false
    }

    fn activate(&self) {
        let Some(window) = self.front() else {
            return;
        };
        let hidden = !window.is_visible().unwrap_or(true);
        if hidden {
            self.state.marks().shown();
        }
        // A window that is minimised or hidden is not brought forward by being focused.
        let shown = window
            .unminimize()
            .and_then(|()| window.show())
            .and_then(|()| window.set_focus());
        if let Err(error) = shown {
            tracing::debug!(%error, "the window could not be brought to the front");
        }
        // A page shown again draws what came while it was hidden; it says when.
        if hidden && let Some(page) = self.state.page_of(window.label()) {
            page.notify(&json!({ "type": "window_shown" }));
        }
    }

    fn quit(&self) {
        // The same way out as closing the window: the sessions are ended on the way.
        self.app.exit(0);
    }

    fn bundled_ui(&self) -> bool {
        !tauri::is_dev()
    }

    fn open_window(&self, window: WindowId, bounds: Option<Bounds>) {
        if self.app.get_webview_window(&label_of(window)).is_some() {
            return;
        }
        if let Err(error) = self.build(window, bounds) {
            tracing::error!(%window, %error, "a window could not be opened");
            return;
        }
        // Where a new window is, is kept as where a moved one is. Not every system says
        // that a window it has just put somewhere moved there: macOS says nothing until
        // the user moves it, and the layout would not know where the window is till then.
        if let Some(shell) = self.app.try_state::<Arc<Self>>() {
            shell.inner().moved(&label_of(window));
        }
    }

    fn copy_text(&self, text: String) {
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            let clipboard = app.state::<crate::clipboard::ClipboardThread>();
            if let Err(error) = clipboard.write(text).await {
                tracing::warn!(%error, "the clipboard could not be written");
            }
        });
    }

    fn hide_window(&self, window: WindowId) {
        let label = label_of(window);
        self.keep_place(&label);
        self.close_settings_with(&label);
        let Some(shown) = self.app.get_webview_window(&label) else {
            return;
        };
        if let Err(error) = shown.hide() {
            tracing::warn!(%error, label, "the window could not be hidden");
        }
    }

    fn close_window(&self, label: &str) {
        let Some(window) = self.app.get_webview_window(label) else {
            return;
        };
        if let Err(error) = window.destroy() {
            tracing::debug!(%error, label, "the window could not be closed");
        }
    }

    fn layout_windows(&self) -> Vec<String> {
        self.app
            .webview_windows()
            .into_keys()
            .filter(|label| window_of(label).is_some())
            .collect()
    }

    fn open_settings(&self, section: Option<&str>, from: Option<WindowId>) {
        let Some(open) = self.app.get_webview_window(SETTINGS_LABEL) else {
            if let Err(error) = self.build_settings(section, from) {
                tracing::error!(%error, "the settings window could not be opened");
            }
            return;
        };
        // A window that is minimised or hidden is not brought forward by being focused.
        let shown = open
            .unminimize()
            .and_then(|()| open.show())
            .and_then(|()| open.set_focus());
        if let Err(error) = shown {
            tracing::debug!(%error, "the settings window could not be brought to the front");
        }
        if let Some(page) = self.state.page_of(SETTINGS_LABEL) {
            page.notify(&json!({
                "type": "settings_show",
                "section": settings_section(section),
            }));
        }
    }

    fn window_focused(&self, window: WindowId) -> bool {
        self.app
            .get_webview_window(&label_of(window))
            .is_some_and(|open| open.is_focused().unwrap_or(false))
    }

    fn request_attention(&self, window: WindowId) {
        let Some(open) = self.app.get_webview_window(&label_of(window)) else {
            return;
        };
        if let Err(error) = open.request_user_attention(Some(UserAttentionType::Informational)) {
            tracing::debug!(%error, %window, "the window could not ask for attention");
        }
    }

    fn notify(&self, title: &str, body: &str) {
        use tauri_plugin_notification::NotificationExt;
        let shown = self
            .app
            .notification()
            .builder()
            .title(title)
            .body(body)
            .show();
        if let Err(error) = shown {
            tracing::warn!(%error, "a notification could not be shown");
        }
    }

    fn ask_close(&self, window: WindowId) {
        let Some(open) = self.app.get_webview_window(&label_of(window)) else {
            return;
        };
        // Asked as the window's own control asks, so what closing means, and whether
        // the user is asked first, is decided in one place.
        if let Err(error) = open.close() {
            tracing::debug!(%error, %window, "the window could not be asked to close");
        }
    }

    fn set_title_bar(&self, custom: bool) {
        for (label, window) in self.app.webview_windows() {
            if !has_own_bar(&label) {
                continue;
            }
            #[cfg(target_os = "macos")]
            let set = window.set_title_bar_style(if custom {
                tauri::TitleBarStyle::Overlay
            } else {
                tauri::TitleBarStyle::Visible
            });
            #[cfg(not(target_os = "macos"))]
            let set = window.set_decorations(!custom);
            if let Err(error) = set {
                tracing::debug!(%error, label, "the window's title bar could not be changed");
            }
        }
    }

    fn set_corners(&self, corners: WindowCorners) {
        for window in self.app.webview_windows().values() {
            set_corners(window, corners);
        }
    }
}

/// Asks the window system to round a window's frame as the settings say. Only
/// Windows 11 lets an application choose; elsewhere, and on older Windows, the frame
/// stays as the system draws it.
#[cfg(windows)]
fn set_corners(window: &WebviewWindow, corners: WindowCorners) {
    use windows_sys::Win32::Graphics::Dwm::{
        DWM_WINDOW_CORNER_PREFERENCE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT,
        DWMWCP_DONOTROUND, DWMWCP_ROUNDSMALL, DwmSetWindowAttribute,
    };

    let label = window.label();
    let hwnd = match window.hwnd() {
        Ok(hwnd) => hwnd,
        Err(error) => {
            tracing::debug!(%error, label, "the window has no handle to round");
            return;
        }
    };
    let preference: DWM_WINDOW_CORNER_PREFERENCE = match corners {
        WindowCorners::Round => DWMWCP_DEFAULT,
        WindowCorners::Small => DWMWCP_ROUNDSMALL,
        WindowCorners::Square => DWMWCP_DONOTROUND,
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (attribute, size) = (
        DWMWA_WINDOW_CORNER_PREFERENCE as u32,
        size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
    );
    // SAFETY: the handle is the window's own and lives as long as `window`; the value
    // is read during the call only, and `size` is its size.
    let result =
        unsafe { DwmSetWindowAttribute(hwnd.0, attribute, (&raw const preference).cast(), size) };
    if result == 0 {
        tracing::debug!(label, ?corners, "the window's corners were set");
    } else {
        tracing::debug!(label, result, "the window system did not take the corners");
    }
}

#[cfg(not(windows))]
fn set_corners(_window: &WebviewWindow, _corners: WindowCorners) {}

/// What the window may be called, given what a page asked for: no control characters,
/// nothing that changes the direction text is read in, and no more than a line of it.
fn window_title(asked: &str) -> String {
    let mut title = String::new();
    for character in asked.chars() {
        if character.is_control() || is_direction_mark(character) {
            continue;
        }
        if title.len() + character.len_utf8() > TITLE_MAX_BYTES {
            break;
        }
        title.push(character);
    }
    if title.trim().is_empty() {
        DEFAULT_TITLE.to_owned()
    } else {
        title
    }
}

/// Whether a character overrides or isolates the direction of the text around it. Such
/// characters can make a title read as something other than what it is.
fn is_direction_mark(character: char) -> bool {
    matches!(character, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// How a window may be placed as it is made, so that it can be shown at once.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Early {
    /// Where the system puts a new window, at the configured size.
    Default,
    /// At this place and size in logical pixels of the main screen.
    At {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        maximised: bool,
    },
}

/// Whether a window placed at `placement` (or where the system puts one) can be put
/// there as it is made: only places on the main screen can, since a window is made at
/// that screen's scale. A full-screen window is set so once it is made.
fn early_place(placement: Option<&crate::bounds::Placement>, screens: &[Screen]) -> Option<Early> {
    let Some(placement) = placement else {
        return Some(Early::Default);
    };
    let main = screens.first()?;
    if placement.fullscreen || !(main.scale.is_finite() && main.scale > 0.0) {
        return None;
    }
    let inside = placement.x >= main.x
        && placement.y >= main.y
        && i64::from(placement.x) + i64::from(placement.width)
            <= i64::from(main.x) + i64::from(main.width)
        && i64::from(placement.y) + i64::from(placement.height)
            <= i64::from(main.y) + i64::from(main.height);
    inside.then(|| Early::At {
        x: f64::from(placement.x) / main.scale,
        y: f64::from(placement.y) / main.scale,
        width: f64::from(placement.width) / main.scale,
        height: f64::from(placement.height) / main.scale,
        maximised: placement.maximised,
    })
}

/// The colour scheme the system's apps are asked to use, where it can be read before a
/// window exists: the first window is filled with its theme's colour as it is made.
#[cfg(windows)]
pub fn system_scheme() -> Option<lume_config::ColorScheme> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};

    let key: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
        .encode_utf16()
        .chain([0])
        .collect();
    let value: Vec<u16> = "AppsUseLightTheme".encode_utf16().chain([0]).collect();
    let mut light: u32 = 0;
    let mut size = u32::try_from(std::mem::size_of::<u32>()).ok()?;
    // SAFETY: both names end in a zero, and the value is read into a u32 whose size is
    // given; nothing else is written.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut light).cast(),
            &raw mut size,
        )
    };
    (status == 0).then_some(if light == 0 {
        lume_config::ColorScheme::Dark
    } else {
        lume_config::ColorScheme::Light
    })
}

/// Elsewhere the scheme is known once a window is there to ask.
#[cfg(not(windows))]
pub fn system_scheme() -> Option<lume_config::ColorScheme> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_of_the_layout_has_one_label_and_no_other_label_names_it() {
        let window = WindowId::new(12);
        assert_eq!(label_of(window), "w-12");
        assert_eq!(window_of("w-12"), Some(window));
        for label in ["main", "w-", "w-012", "w-+12", "w12", "w-12 ", "x-12"] {
            assert_eq!(window_of(label), None, "{label}");
        }
    }

    #[test]
    fn the_settings_window_is_no_window_of_the_layout_and_draws_its_own_bar() {
        assert_eq!(window_of(SETTINGS_LABEL), None);
        assert!(has_own_bar(SETTINGS_LABEL));
        assert!(has_own_bar("w-3"));
        assert!(!has_own_bar(LABEL));
    }

    #[test]
    fn a_section_is_a_short_plain_word_and_anything_else_is_none() {
        assert_eq!(settings_section(Some("appearance")), Some("appearance"));
        assert_eq!(settings_section(Some("plugin-2")), Some("plugin-2"));
        assert_eq!(
            settings_section(Some("plugin:acme.tools")),
            Some("plugin:acme.tools")
        );
        for asked in [
            "",
            "Appearance",
            "a b",
            "a#b",
            "a/b",
            "a?b=c",
            "..",
            "a..b",
            ".a",
            ":a",
            "é",
        ] {
            assert_eq!(settings_section(Some(asked)), None, "{asked}");
        }
        let long = "a".repeat(SETTINGS_SECTION_MAX_BYTES + 1);
        assert_eq!(settings_section(Some(&long)), None);
        assert_eq!(settings_section(None), None);
    }

    #[test]
    fn the_settings_page_opens_at_the_section_named() {
        assert_eq!(settings_address(Some("terminal")), "settings.html#terminal");
        assert_eq!(settings_address(None), "settings.html");
        assert_eq!(settings_address(Some("x#y")), "settings.html");
    }

    #[test]
    fn a_window_is_centred_on_its_screen_and_kept_inside_a_small_one() {
        assert_eq!(centred((0, 0, 1920, 1040), (980, 680)), (470, 180));
        // A second screen to the left of the main one, and above it.
        assert_eq!(centred((-1280, -200, 1280, 984), (980, 680)), (-1130, -48));
        assert_eq!(centred((100, 50, 800, 600), (980, 680)), (100, 50));
    }

    #[test]
    fn closing_asks_only_when_told_to_with_something_running_and_a_page_to_ask() {
        assert!(close_asks(true, true, true, false));
        // The setting is off, nothing runs, no page could ask, or the user said yes.
        assert!(!close_asks(false, true, true, false));
        assert!(!close_asks(true, false, true, false));
        assert!(!close_asks(true, true, false, false));
        assert!(!close_asks(true, true, true, true));
    }

    #[test]
    fn an_ordinary_title_is_kept() {
        assert_eq!(window_title("vim: notes.txt"), "vim: notes.txt");
        assert_eq!(window_title("日本語 ~ zsh"), "日本語 ~ zsh");
    }

    #[test]
    fn an_empty_title_becomes_the_applications_name() {
        assert_eq!(window_title(""), "Lume");
        assert_eq!(window_title("  \u{7}\n"), "Lume");
    }

    #[test]
    fn control_characters_and_direction_marks_are_dropped() {
        assert_eq!(window_title("a\u{1b}[31mb\r\nc"), "a[31mbc");
        assert_eq!(window_title("safe\u{202e}txt.exe"), "safetxt.exe");
    }

    #[test]
    fn a_long_title_is_cut_between_characters() {
        let title = window_title(&"é".repeat(TITLE_MAX_BYTES));
        assert_eq!(title.len(), TITLE_MAX_BYTES);
        assert!(title.chars().all(|character| character == 'é'));
    }
}
