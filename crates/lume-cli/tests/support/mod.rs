//! What the tests that drive the application from outside share: starting it with folders
//! of its own, asking it things through `lume ctl`, and looking into its pages.

#![allow(dead_code)]

pub mod drive;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

/// How long the application may take to start, and to close.
pub const START: Duration = Duration::from_secs(60);

/// How long `lume ctl` waits for text or an exit, in seconds, as it takes it.
pub const WAIT: &str = "60";

/// How long a window's layout stays as it is before it counts as settled.
const SETTLING: Duration = Duration::from_secs(1);

pub const APPLICATION: &str = if cfg!(windows) {
    "lume-gui.exe"
} else {
    "lume-gui"
};

/// What an application writes to its standard error is kept in its folder, under this name.
const ERRORS: &str = "errors.txt";

pub static NEXT: AtomicU32 = AtomicU32::new(1);

thread_local! {
    /// The logs of the applications the test on this thread started, in order.
    static STARTED_LOGS: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The answer of one `lume ctl` command.
pub struct Answer {
    pub status: i32,
    pub json: Value,
}

impl Answer {
    pub fn ok(self, what: &str) -> Value {
        assert_eq!(self.status, 0, "{what} failed: {}", self.json);
        self.json
    }
}

/// Where the tests' applications run their sessions unless a test says otherwise:
/// inside the application, so that a test's shells end when its application closes.
pub const IN_PROCESS_HOST: &str = "\n[host]\nmode = \"in-process\"\n";

/// A running application with an endpoint of its own.
pub struct App {
    pub child: Option<Child>,
    pub endpoint: String,
    pub log: PathBuf,
    /// Where the application keeps its configuration and its saved workspaces.
    pub home: PathBuf,
    /// Whether the folder is removed when the application has closed.
    pub keep_home: bool,
}

/// The configuration the tests' applications run with: a shell for the first pane that
/// starts fast and keeps no history of what is typed.
pub fn configuration() -> String {
    let (shell, args) = if cfg!(windows) {
        ("cmd.exe", "[\"/d\"]")
    } else {
        ("/bin/sh", "[]")
    };
    // A Rex server of the user's own is none of the tests' business.
    format!("[terminal]\nshell = \"{shell}\"\nshell-args = {args}\n\n[rex]\nlocal = false\n")
}

pub fn lume() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_lume"))
}

pub fn application() -> PathBuf {
    let beside = lume().with_file_name(APPLICATION);
    assert!(
        beside.is_file(),
        "{} is not there. Run `cargo xtask build` first, or run these tests with \
         `cargo xtask e2e`.",
        beside.display()
    );
    beside
}

impl App {
    /// Starts an application that has never run before.
    pub fn start() -> Self {
        Self::start_with("")
    }

    /// Starts an application that has never run before, with `settings` added to the
    /// configuration the tests' applications run with.
    pub fn start_with(settings: &str) -> Self {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let home = std::env::temp_dir().join(format!("lume-e2e-{}-{number}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("config")).expect("a folder for the configuration");
        let host = if settings.contains("[host]") {
            ""
        } else {
            IN_PROCESS_HOST
        };
        std::fs::write(
            home.join("config").join("config.toml"),
            configuration() + host + settings,
        )
        .expect("the configuration is written");
        Self::start_in(home, false)
    }

    /// Starts an application whose configuration and saved workspaces are in `home`.
    pub fn start_in(home: PathBuf, keep_home: bool) -> Self {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        Self::start_on(
            home,
            keep_home,
            format!("e2e-{}-{number}", std::process::id()),
        )
    }

    /// The same, with these variables added to the application's environment.
    pub fn start_in_with(home: PathBuf, environment: &[(&str, String)]) -> Self {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let endpoint = format!("e2e-{}-{number}", std::process::id());
        Self::start_on_with(home, false, endpoint, environment)
    }

    /// Starts an application on `endpoint`, whose configuration and saved workspaces
    /// are in `home`. An application on the endpoint of one before it uses the session
    /// host that one used.
    pub fn start_on(home: PathBuf, keep_home: bool, endpoint: String) -> Self {
        Self::start_on_with(home, keep_home, endpoint, &[])
    }

    /// The same, with these variables added to the application's environment.
    pub fn start_on_with(
        home: PathBuf,
        keep_home: bool,
        endpoint: String,
        environment: &[(&str, String)],
    ) -> Self {
        Self::start_as(home, keep_home, endpoint, environment, &[])
    }

    /// The same, with these arguments added to the application's.
    pub fn start_as(
        home: PathBuf,
        keep_home: bool,
        endpoint: String,
        environment: &[(&str, String)],
        arguments: &[&str],
    ) -> Self {
        // A log of its own for each start: an application started again on the same
        // endpoint keeps what the one before it logged, for a test that fails after both.
        let start = NEXT.fetch_add(1, Ordering::Relaxed);
        let log = std::env::temp_dir().join(format!("lume-{endpoint}-{start}.log"));
        let _ = std::fs::remove_file(&log);
        STARTED_LOGS.with(|logs| logs.borrow_mut().push(log.clone()));
        let errors = std::fs::File::create(home.join(ERRORS)).expect("a file for its errors");
        forget_port(environment);
        let child = Command::new(application())
            .args(["--endpoint", &endpoint])
            .args(arguments)
            .env("LUME_LOG", "trace")
            .env("LUME_LOG_FILE", &log)
            .env("LUME_CONFIG_DIR", home.join("config"))
            .env("LUME_STATE_DIR", home.join("state"))
            .envs(environment.iter().map(|(name, value)| (*name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(errors)
            .spawn()
            .expect("the application starts");
        let app = Self {
            child: Some(child),
            endpoint,
            log,
            home,
            keep_home,
        };

        // The endpoint is served before the window is up; the first answer is the sign
        // that the application is running.
        let deadline = Instant::now() + START;
        loop {
            let status = app.ctl(&["status"]);
            if status.status == 0 {
                assert_eq!(
                    status.json["bundled_ui"], true,
                    "the application was built without its page. Run `cargo xtask build`."
                );
                return app;
            }
            assert!(
                Instant::now() < deadline,
                "the application did not start: {}",
                status.json
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn ctl(&self, args: &[&str]) -> Answer {
        ctl_at(&self.endpoint, args)
    }

    /// The application's status once the pane that has the keyboard has a session. The
    /// endpoint answers before the page has had the session started, so a status read
    /// straight after the start may name none yet.
    pub fn status_with_session(&self) -> Value {
        let deadline = Instant::now() + START;
        loop {
            let status = self.ctl(&["status"]).ok("status");
            if status["focused"]["session"].is_string() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "the focused pane never had a session: {status}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The application's status once its window has settled: the pane that has the
    /// keyboard has a session, the window's page has attached to it, and neither where
    /// the window is nor the size of that pane's terminal has changed for a while.
    ///
    /// A window lays itself out while it starts, and on some systems goes on doing so
    /// after its first terminal has started. A size given to a pane before then gives
    /// way to the grid that fits the pane once it is laid out. Until the page has
    /// attached, nothing changes at all: the session keeps the grid planned for the
    /// window, and the page puts the one that fits its pane in its place.
    pub fn settled(&self) -> Value {
        let status = self.status_with_session();
        let session = status["focused"]["session"]
            .as_str()
            .expect("the focused pane's session")
            .to_owned();
        self.until_attached(&session);
        let deadline = Instant::now() + START;
        let mut last = None;
        loop {
            let size = self.ctl(&["capture"]).ok("capture")["size"].clone();
            let bounds = self.layout()["workspace"]["windows"][0]["bounds"].clone();
            let now = (size, bounds);
            if last.as_ref() == Some(&now) {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "the window never settled: the terminal is {}, the window at {}",
                now.0,
                now.1
            );
            last = Some(now);
            std::thread::sleep(SETTLING);
        }
    }

    /// Waits until a page has attached to `session`.
    pub fn until_attached(&self, session: &str) {
        let deadline = Instant::now() + START;
        loop {
            let listed = self.ctl(&["list"]).ok("list");
            let attached = listed["sessions"].as_array().is_some_and(|sessions| {
                sessions.iter().any(|entry| {
                    entry["info"]["id"] == session && entry["info"]["attached"] == true
                })
            });
            if attached {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no page attached to session {session}: {listed}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Types a line into the pane that has the keyboard.
    pub fn type_line(&self, line: &str) {
        self.ctl(&["send", "--enter", "--", line]).ok("send");
    }

    /// Waits until `text` is on the screen of the pane that has the keyboard.
    pub fn wait_text(&self, text: &str) -> Value {
        self.ctl(&["wait", "--text", text])
            .ok(&format!("waiting for {text:?}"))
    }

    /// Types a line into a pane, whether or not its tab is on show.
    pub fn type_line_in(&self, pane: &str, line: &str) {
        self.ctl(&["send", "--pane", pane, "--enter", "--", line])
            .ok("send");
    }

    /// Waits until `text` is on the screen of a pane.
    pub fn wait_text_in(&self, pane: &str, text: &str) -> Value {
        self.ctl(&["wait", "--pane", pane, "--text", text])
            .ok(&format!("waiting for {text:?} in {pane}"))
    }

    /// The layout: its windows, their tabs, and the panes in them.
    pub fn layout(&self) -> Value {
        self.ctl(&["layout", "view"]).ok("layout view")
    }

    /// The layout once it says where its first window is on the desktop. A window
    /// tells where it is a moment after it was last moved, so this also waits for the
    /// place to have stopped changing.
    pub fn layout_with_bounds(&self) -> Value {
        let deadline = Instant::now() + START;
        let mut last = Value::Null;
        loop {
            let layout = self.layout();
            let bounds = layout["workspace"]["windows"][0]["bounds"].clone();
            if bounds.is_object() && bounds == last {
                return layout;
            }
            assert!(
                Instant::now() < deadline,
                "the window never said where it is: {layout}"
            );
            last = bounds;
            std::thread::sleep(Duration::from_millis(1500));
        }
    }

    /// The workspaces there are, and which is on show.
    pub fn workspaces(&self) -> Value {
        self.ctl(&["workspaces"]).ok("workspaces")
    }

    /// Waits until there are `count` sessions.
    pub fn until_sessions(&self, count: usize, what: &str) {
        let deadline = Instant::now() + START;
        loop {
            let listed = self.ctl(&["list"]).ok("list");
            if listed["sessions"].as_array().map_or(0, Vec::len) == count {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {listed}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The process behind the session a pane shows.
    pub fn pid_of(&self, pane: &str) -> u32 {
        let listed = self.ctl(&["list"]).ok("list");
        listed["sessions"]
            .as_array()
            .expect("a list of sessions")
            .iter()
            .find(|session| session["pane"] == pane)
            .and_then(|session| session["info"]["pid"].as_u64())
            .unwrap_or_else(|| panic!("pane {pane} shows no session: {listed}")) as u32
    }

    /// The ids of the operating-system processes behind the sessions.
    pub fn session_pids(&self) -> Vec<u32> {
        let listed = self.ctl(&["list"]).ok("list");
        listed["sessions"]
            .as_array()
            .expect("a list of sessions")
            .iter()
            .filter_map(|session| session["info"]["pid"].as_u64())
            .map(|pid| pid as u32)
            .collect()
    }

    /// Waits until the application's process has ended of its own accord, and checks
    /// that it ended well.
    pub fn until_closed(mut self, what: &str) {
        let mut child = self.child.take().expect("the application is running");
        let deadline = Instant::now() + START;
        loop {
            if let Some(status) = child.try_wait().expect("the application can be waited for") {
                assert!(status.success(), "{}", self.ended_badly(status));
                break;
            }
            if Instant::now() >= deadline {
                // Not left running: the test has failed, and its shells go with it.
                self.keep_threads(&child);
                self.child = Some(child);
                panic!("{what}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !self.keep_home {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    /// The lines on the screen of the pane that has the keyboard.
    pub fn screen(&self) -> Vec<String> {
        let captured = self.ctl(&["capture"]).ok("capture");
        captured["lines"]
            .as_array()
            .expect("the lines of a screen")
            .iter()
            .map(|line| line.as_str().unwrap_or_default().to_owned())
            .collect()
    }

    /// What the application wrote to its standard error so far: what panicked, above all.
    pub fn errors(&self) -> String {
        std::fs::read_to_string(self.home.join(ERRORS)).unwrap_or_default()
    }

    /// What is said of an application that ended with `status`, which is not success:
    /// what it wrote to its standard error, and the end of its log. Its home goes with the
    /// test, and the log is not kept by whoever runs the tests elsewhere.
    fn ended_badly(&self, status: std::process::ExitStatus) -> String {
        format!(
            "the application ended with {status}\n--- its errors\n{}\n--- the end of its log\n{}",
            self.errors().trim_end(),
            self.log_tail()
        )
    }

    /// The last lines of the application's log.
    fn log_tail(&self) -> String {
        const LOG_LINES: usize = 40;
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        let lines: Vec<&str> = log.lines().collect();
        lines[lines.len().saturating_sub(LOG_LINES)..].join("\n")
    }

    /// Keeps the logs of every application the failed test started, and what this one
    /// wrote to its standard error, where the runner of the tests keeps what the suites
    /// produced, under the test's name. They are otherwise lost with the machine the
    /// tests ran on.
    fn keep_for_failure(&self) {
        let Some((folder, test)) = failure_folder() else {
            return;
        };
        let mut logs = STARTED_LOGS.with(|logs| logs.borrow().clone());
        if !logs.contains(&self.log) {
            logs.push(self.log.clone());
        }
        for log in &logs {
            if let Some(name) = log.file_name() {
                let kept = folder.join(format!("{test}-{}", name.to_string_lossy()));
                let _ = std::fs::copy(log, kept);
            }
        }
        let errors = folder.join(format!("{test}-{}.errors.txt", self.endpoint));
        let _ = std::fs::write(errors, self.errors());
    }

    /// Writes down what each thread of an application that will not close is doing,
    /// with the files a failed test leaves: a log that stops says nothing of where the
    /// application stopped. Only macOS has a tool for it that anyone may run on their
    /// own programs; elsewhere nothing is written.
    fn keep_threads(&self, child: &Child) {
        if !cfg!(target_os = "macos") {
            return;
        }
        let Some((folder, test)) = failure_folder() else {
            return;
        };
        let file = folder.join(format!("{test}-{}.threads.txt", self.endpoint));
        let _ = Command::new("sample")
            .args([&child.id().to_string(), "2", "-file"])
            .arg(&file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// Ends the application's process at once, as a crash would.
    pub fn kill(mut self) {
        let mut child = self.child.take().expect("the application is running");
        child.kill().expect("the application can be ended");
        let _ = child.wait();
    }

    /// Asks the application to close and waits until its process has ended.
    pub fn quit(self) -> PathBuf {
        self.quit_with(&["quit"])
    }

    /// Asks the application to close with `request`, and waits until its process has
    /// ended.
    pub fn quit_with(mut self, request: &[&str]) -> PathBuf {
        self.ctl(request).ok("quit");
        let mut child = self.child.take().expect("the application is running");
        let deadline = Instant::now() + START;
        loop {
            if let Some(status) = child.try_wait().expect("the application can be waited for") {
                assert!(status.success(), "{}", self.ended_badly(status));
                break;
            }
            if Instant::now() >= deadline {
                // Not left running into the tests after this one: it is ended as the
                // test fails, and what it logged is kept, and where its threads were.
                self.keep_threads(&child);
                self.child = Some(child);
                panic!(
                    "the application did not close\n--- the end of its log\n{}",
                    self.log_tail()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !self.keep_home {
            let _ = std::fs::remove_dir_all(&self.home);
        }
        self.log.clone()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Reached with the application still running only when a test failed. It is asked
        // to close, so that its shells are ended with it, and killed only if it will not.
        if let Some(mut child) = self.child.take() {
            let _ = self.ctl(&["quit"]);
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut ended = false;
            while Instant::now() < deadline {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    ended = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if !ended {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        // Kept once the application has ended, so that the log holds all it wrote.
        if std::thread::panicking() {
            self.keep_for_failure();
        }
    }
}

/// Where what a failed test leaves is kept, where the runner of the tests keeps what the
/// suites produced, and the test's name, which the files there begin with.
fn failure_folder() -> Option<(PathBuf, String)> {
    let target = lume().parent().and_then(Path::parent)?;
    let folder = target.join("harness").join("e2e");
    std::fs::create_dir_all(&folder).ok()?;
    let test = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "-");
    Some((folder, test))
}

/// The answer of `lume ctl` for the application on `endpoint`, running or not.
pub fn ctl_at(endpoint: &str, args: &[&str]) -> Answer {
    let output = Command::new(lume())
        .args(["ctl", "--endpoint", endpoint, "--timeout", WAIT])
        .args(args)
        .output()
        .expect("lume runs");
    let text = String::from_utf8_lossy(&output.stdout);
    Answer {
        status: output.status.code().unwrap_or(-1),
        json: serde_json::from_str(text.trim()).unwrap_or(Value::String(text.into_owned())),
    }
}

/// The ids of the panes of a tab's tree, in the order they are laid out.
pub fn panes_of(node: &Value) -> Vec<String> {
    match node["type"].as_str() {
        Some("pane") => vec![node["id"].as_str().expect("a pane id").to_owned()],
        _ => node["children"]
            .as_array()
            .expect("a split's children")
            .iter()
            .flat_map(panes_of)
            .collect(),
    }
}

/// The panes of each tab of a layout's first window.
pub fn tabs_of(layout: &Value) -> Vec<Vec<String>> {
    layout["workspace"]["windows"][0]["centre"]["tabs"]
        .as_array()
        .expect("the window's tabs")
        .iter()
        .map(|tab| panes_of(&tab["root"]))
        .collect()
}

/// What a pane of a layout shows.
pub fn content_of(layout: &Value, pane: &str) -> Value {
    pub fn find(node: &Value, pane: &str) -> Option<Value> {
        match node["type"].as_str() {
            Some("pane") => (node["id"] == pane).then(|| node["content"].clone()),
            _ => node["children"]
                .as_array()?
                .iter()
                .find_map(|child| find(child, pane)),
        }
    }
    layout["workspace"]["windows"][0]["centre"]["tabs"]
        .as_array()
        .expect("the window's tabs")
        .iter()
        .find_map(|tab| find(&tab["root"], pane))
        .unwrap_or_else(|| panic!("the layout has no pane {pane}: {layout}"))
}

/// What a test tells the editor `vim` with `--cmd`, as it starts: not to be told of the
/// focus. After its terminal was given another size, Git's takes what it is told for
/// keys, and does what they stand for.
pub const VIM_WITHOUT_FOCUS: &str = "silent! set t_fe= t_fd=";

/// Whether a program of this name is on the search path.
pub fn on_path(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let names: Vec<String> = if cfg!(windows) {
        vec![format!("{program}.exe"), program.to_owned()]
    } else {
        vec![program.to_owned()]
    };
    std::env::split_paths(&path).any(|dir| names.iter().any(|name| dir.join(name).is_file()))
}

/// A port on this machine that nothing listens on now.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a port on this machine")
        .port()
}

/// The pages of an application that was started with a debugging port, looked into
/// from outside. Only WebView2 has such a port.
///
/// The webview's browser chooses the port as it starts, and writes it into the folder
/// it keeps its data in. A port chosen for it beforehand may have been taken by the
/// time the browser opens it, and the browser then goes on without one.
pub struct Pages {
    /// The folder the webview keeps its data in, which is the application's alone.
    pub folder: PathBuf,
}

/// The variable that names the folder a WebView2 keeps its data in.
const WEBVIEW_FOLDER: &str = "WEBVIEW2_USER_DATA_FOLDER";

/// Where a WebView2 whose data is in `folder` writes the debugging port it opened.
fn port_file(folder: &Path) -> PathBuf {
    folder.join("EBWebView").join("DevToolsActivePort")
}

/// Takes away the debugging port an application before this one wrote into the folder
/// its webview is to keep its data in: that port is no longer open, and the one the
/// new application's webview opens is written when it starts.
fn forget_port(environment: &[(&str, String)]) {
    if let Some((_, folder)) = environment.iter().find(|(name, _)| *name == WEBVIEW_FOLDER) {
        let _ = std::fs::remove_file(port_file(Path::new(folder)));
    }
}

/// All the text of a page, the text inside its components' own trees included, with
/// nothing put between the pieces.
pub const PAGE_TEXT: &str = "(() => { const out = []; const walk = (node) => { \
    if (node.nodeName === 'STYLE' || node.nodeName === 'SCRIPT') return;     if (node.nodeType === 3) out.push(node.nodeValue); \
    if (node.shadowRoot) walk(node.shadowRoot); \
    for (const child of node.childNodes) walk(child); }; \
    walk(document.documentElement); return out.join(''); })()";

impl Pages {
    /// The pages of an application whose webview is to keep its data in `folder`.
    pub fn in_folder(folder: PathBuf) -> Self {
        Self { folder }
    }

    /// What the application is started with so that its webview opens a debugging port
    /// of its own choosing, with a browser of its own.
    pub fn environment(&self) -> [(&'static str, String); 2] {
        [
            (
                "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
                "--remote-debugging-port=0".to_owned(),
            ),
            (WEBVIEW_FOLDER, self.folder.display().to_string()),
        ]
    }

    /// The debugging port the webview opened, once it has said which.
    pub fn port(&self) -> Option<u16> {
        let said = std::fs::read_to_string(port_file(&self.folder)).ok()?;
        said.lines().next()?.trim().parse().ok()
    }

    /// Whether the debugging port answers within `wait`. Some machines' webviews never
    /// open it: on Windows runners of GitHub Actions the webview writes no port at all,
    /// so a test there checks what it can without looking into the page.
    pub fn answering(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        loop {
            let answers = self.port().is_some_and(|port| {
                let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
                std::net::TcpStream::connect_timeout(&address, Duration::from_millis(500)).is_ok()
            });
            if answers {
                return true;
            }
            if Instant::now() >= deadline {
                eprintln!(
                    "the webview's debugging port ({:?}) never answered: the page is not \
                     looked into",
                    self.port()
                );
                return false;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The debugging port, waited for.
    fn port_now(&self) -> u16 {
        let deadline = Instant::now() + START;
        loop {
            if let Some(port) = self.port() {
                return port;
            }
            assert!(
                Instant::now() < deadline,
                "the webview never said which debugging port it opened: {} is not there",
                port_file(&self.folder).display()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// What `expression` gives in the page whose address holds `part`; nothing while
    /// there is no such page or it does not answer.
    pub fn evaluate(&self, part: &str, expression: &str) -> Option<Value> {
        // Why the page was not reached, said once each time it changes: a test that
        // waits in vain then says what stood in its way.
        let unreached = |why: String| -> Option<Value> {
            static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
            let mut last = LAST
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *last != why {
                eprintln!("looking into {part}: {why}");
                *last = why;
            }
            None
        };
        let Some(port) = self.port() else {
            return unreached(format!(
                "the webview has not said which debugging port it opened: {} is not there",
                port_file(&self.folder).display()
            ));
        };
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/frame.mjs");
        let output = Command::new("node")
            .arg(script)
            .args([&port.to_string(), part, expression])
            .stdin(Stdio::null())
            .output()
            .expect("node runs: the tests that look into a view need it");
        if !output.status.success() {
            return unreached(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        }
        serde_json::from_slice(&output.stdout).ok()
    }

    /// Presses keys in the page whose address holds `part`, one after another, as a
    /// keyboard does. What a key may be is said in `keys.mjs`.
    pub fn press(&self, part: &str, keys: &[&str]) {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/keys.mjs");
        let output = Command::new("node")
            .arg(script)
            .args([&self.port_now().to_string(), part])
            .args(keys)
            .stdin(Stdio::null())
            .output()
            .expect("node runs: the tests that look into a view need it");
        assert!(
            output.status.success(),
            "pressing {keys:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Waits until the text of the page whose address holds `part` holds every one of
    /// `wanted`, and gives the text back.
    pub fn until_text(&self, part: &str, wanted: &[&str]) -> String {
        let deadline = Instant::now() + START;
        loop {
            let text = self
                .evaluate(part, PAGE_TEXT)
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default();
            if wanted.iter().all(|one| text.contains(one)) {
                return text;
            }
            assert!(
                Instant::now() < deadline,
                "the page {part} never showed {wanted:?}:\n{text}"
            );
            std::thread::sleep(Duration::from_millis(300));
        }
    }
}
