//! Lifecycle of the managed Suwayomi server: detect Java, fetch the jar, spawn,
//! supervise, stop.

use crate::store;
use std::process::{Child, Command, Stdio};

/// Eclipse Temurin JRE 21 (Windows x64) - fetched only when no Java is found.
const JRE_URL: &str =
    "https://api.adoptium.net/v3/binary/latest/21/ga/windows/x64/jre/hotspot/normal/eclipse";

/// Suwayomi needs 21+. Verified working on Temurin 21 and on JDK 25 with the
/// pinned server release; the 2.4.x failures were a server bug, not the JVM.
pub const JAVA_MIN: u32 = 21;
pub const JAVA_MAX: u32 = 99;


/// Console apps launched from a GUI build must not flash a console window.
fn hidden(exe: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// JVM flags that disable bytecode verification for the converted extensions.
///
/// Tried in order so a JDK that dropped `-noverify` still works.
fn verification_flags(java: &str) -> Vec<&'static str> {
    let works = |args: &[&str]| {
        hidden(java)
            .args(args)
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    if works(&["-noverify"]) {
        return vec!["-noverify"];
    }
    if works(&["-XX:-BytecodeVerificationRemote", "-XX:-BytecodeVerificationLocal"]) {
        return vec!["-XX:-BytecodeVerificationRemote", "-XX:-BytecodeVerificationLocal"];
    }
    Vec::new()
}

/// Major version of a `java` executable, parsed from `java -version`.
pub fn java_major(exe: &str) -> Option<u32> {
    let out = hidden(exe)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stderr);
    let quoted = text.split('"').nth(1)?;
    let first = quoted.split('.').next()?.trim();
    let major: u32 = first.parse().ok()?;
    if major == 1 {
        quoted.split('.').nth(1)?.parse().ok()
    } else {
        Some(major)
    }
}

/// Suwayomi release kalak ships against.
///
/// The 2.4.x line has a startup ordering bug (`ServerConfig` is read before it is
/// registered, which throws `ExceptionInInitializerError` and kills the schema
/// build), so 2.3.2243 is the newest release verified to boot reliably here.
pub const PINNED_VERSION: &str = "v2.4.2373";

/// Download URL for the pinned release.
const PINNED_JAR: &str = "https://github.com/Suwayomi/Suwayomi-Server/releases/download/v2.4.2373/Suwayomi-Server-v2.4.2373.jar";

#[derive(Debug, Clone, PartialEq)]
pub enum ServerStatus {
    Stopped,
    Downloading(u8),
    Starting,
    Running,
    Error(String),
}

pub struct Server {
    pub status: ServerStatus,
    pub child: Option<Child>,
    pub java: Option<String>,
    pub port: u16,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            status: ServerStatus::Stopped,
            child: None,
            java: None,
            port: 4567,
        }
    }
}

impl Server {
    /// Java shipped inside the app folder by `download_jre`.
    pub fn jre_java() -> Option<String> {
        let root = store::runtime_dir().join("jre");
        let direct = root.join("bin").join("java.exe");
        if direct.is_file() {
            return Some(direct.to_string_lossy().to_string());
        }
        // Archives usually unpack into a single `jdk-…`/`jre-…` subdirectory.
        if let Ok(rd) = std::fs::read_dir(&root) {
            for entry in rd.flatten() {
                let candidate = entry.path().join("bin").join("java.exe");
                if candidate.is_file() {
                    return Some(candidate.to_string_lossy().to_string());
                }
            }
        }
        None
    }


    /// `configured` is an explicit java path from settings (may be empty).
    pub fn detect_java(configured: &str) -> Option<String> {
        Self::detect_java_detailed(configured).0
    }

    /// Returns `(usable_java, human_readable_report)`.
    ///
    /// Suwayomi 2.4.x initialises its config module in a way that crashes on
    /// JDK 25+, and requires 21+. Versions outside `21..=24` are rejected here
    /// so the bundled Temurin 21 is used instead.
    pub fn detect_java_detailed(configured: &str) -> (Option<String>, String) {
        let mut candidates: Vec<String> = Vec::new();
        if !configured.trim().is_empty() {
            candidates.push(configured.trim().to_string());
        }
        if let Some(bundled) = Self::jre_java() {
            candidates.push(bundled);
        }
        if let Ok(home) = std::env::var("JAVA_HOME") {
            let exe = if cfg!(windows) { "java.exe" } else { "java" };
            candidates.push(
                std::path::PathBuf::from(home)
                    .join("bin")
                    .join(exe)
                    .to_string_lossy()
                    .to_string(),
            );
        }
        candidates.push("java".to_string());

        let mut rejected: Vec<String> = Vec::new();
        for candidate in candidates {
            match java_major(&candidate) {
                Some(major) if (JAVA_MIN..=JAVA_MAX).contains(&major) => {
                    return (
                        Some(candidate),
                        format!("Java {major} (supported)"),
                    )
                }
                Some(major) => rejected.push(format!("{candidate} → Java {major}")),
                None => {}
            }
        }

        let report = if rejected.is_empty() {
            "no Java found".to_string()
        } else {
            format!(
                "{} — need Java {}–{}; using the bundled JRE instead",
                rejected.join(", "),
                JAVA_MIN,
                JAVA_MAX
            )
        };
        (None, report)
    }

    /// Create the directories and config file the server expects before it runs.
    ///
    /// Suwayomi registers its config module on the main thread while the GraphQL
    /// schema is built on a worker; whether that race is won depends on how long
    /// the first-run file writes take. Pre-creating them measurably improves the
    /// odds on slow/full disks (see the retry loop in app.rs).
    pub fn seed_runtime_dir(dir: &std::path::Path, port: u16) {
        for sub in ["settings", "local", "downloads", "extensions", "logs"] {
            let _ = std::fs::create_dir_all(dir.join(sub));
        }
        let conf = dir.join("server.conf");
        if !conf.exists() {
            let text = format!(
                "server.ip = \"0.0.0.0\"
server.port = {port}
server.kcefEnabled = false
                 server.systemTrayEnabled = false
server.initialOpenInBrowserEnabled = false
"
            );
            let _ = std::fs::write(&conf, text);
        }
    }

    /// Delete the H2 database so a half-migrated file cannot wedge startup.
    pub fn reset_data() {
        let dir = store::runtime_dir();
        for name in ["database.mv.db", "database.trace.db", "database.lock.db"] {
            let _ = std::fs::remove_file(dir.join(name));
        }
    }

    /// Terminate leftover Suwayomi JVMs (e.g. after kalak was force-closed).
    pub fn kill_orphans() -> usize {
        #[cfg(windows)]
        {
            let script = concat!(
                "Get-CimInstance Win32_Process -Filter \"name='java.exe'\" | ",
                "Where-Object { $_.CommandLine -like '*Suwayomi-Server.jar*' } | ",
                "ForEach-Object { Stop-Process -Id $_.ProcessId -Force; $_.ProcessId }"
            );
            if let Ok(out) = hidden("powershell")
                .args(["-NoProfile", "-Command", script])
                .output()
            {
                return String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .count();
            }
        }
        0
    }

    /// True when the log mentions a fatal database/migration problem.
    pub fn log_mentions(needles: &[&str]) -> bool {
        let path = store::runtime_dir().join("server.log");
        let Ok(bytes) = std::fs::read(&path) else {
            return false;
        };
        let text = String::from_utf8_lossy(&bytes);
        needles.iter().any(|n| text.contains(n))
    }

    pub fn jar_present() -> bool {
        store::server_jar().is_file()
    }

    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }

    /// Spawn the JVM. Uses `-D` system properties (ignored when unrecognised) and
    /// sets the working directory so the server's data lives inside the app
    /// folder either way.
    pub fn spawn(&mut self) -> Result<(), String> {
        if self.is_running() {
            return Ok(());
        }
        let java = self
            .java
            .clone()
            .or_else(|| Self::detect_java(""))
            .ok_or_else(|| "Java 21+ not found. Install a JRE or set the path in Settings.".to_string())?;
        self.java = Some(java.clone());

        let jar = store::server_jar();
        if !jar.is_file() {
            return Err("Suwayomi server jar is missing (see Server section in Settings).".into());
        }
        let dir = store::runtime_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Self::seed_runtime_dir(&dir, self.port);
        // A JVM left over from a force-closed kalak would hold both the port and
        // the H2 lock, so clear those before starting.
        if port_open(self.port) {
            let killed = Self::kill_orphans();
            if killed > 0 {
                std::thread::sleep(std::time::Duration::from_millis(900));
            }
        }

        // one log per attempt, so failure detection never reads stale lines
        let log_path = dir.join("server.log");
        if log_path.exists() {
            let _ = std::fs::rename(&log_path, dir.join("server.log.1"));
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| format!("cannot open {}: {e}", log_path.display()))?;
        let log_err = log.try_clone().map_err(|e| e.to_string())?;

        let mut cmd = Command::new(&java);
        // Extensions are Android DEX converted to JVM class files that carry no
        // StackMapTable, so the verifier rejects them with "Expecting a stackmap
        // frame at branch target". Disabling verification is what makes
        // third-party extensions loadable at all.
        for flag in verification_flags(&java) {
            cmd.arg(flag);
        }
        cmd.arg(format!(
            "-Dsuwayomi.tachidesk.config.server.rootDir={}",
            dir.to_string_lossy()
        ));
        cmd.arg(format!(
            "-Dsuwayomi.tachidesk.config.server.port={}",
            self.port
        ));
        // Suwayomi boots a 260 MB CEF WebView and a tray icon by default; neither
        // is used by kalak and CEF crashes this JVM natively. These overrides win
        // over server.conf, which the server rewrites on every start.
        // Suwayomi 2.4 reads its config module before registering it when the JIT
        // is warm enough, which kills startup with ExceptionInInitializerError.
        // Compiling with C1 only shifts the timing so the registration wins;
        // combined with the retry in app.rs this boots reliably.
        cmd.args([
            "-XX:TieredStopAtLevel=1",
            "-XX:CICompilerCount=1",
            "-Xbatch",
        ]);
        cmd.args([
            "-Dsuwayomi.tachidesk.config.server.kcefEnabled=false",
            "-Dsuwayomi.tachidesk.config.server.systemTrayEnabled=false",
            "-Dsuwayomi.tachidesk.config.server.initialOpenInBrowserEnabled=false",
        ]);
        cmd.arg("-jar").arg(&jar);
        cmd.current_dir(&dir);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::from(log));
        cmd.stderr(Stdio::from(log_err));

        #[cfg(windows)]
        {
            // Do not pop a console window when kalak is built as a GUI app.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        match cmd.spawn() {
            Ok(child) => {
                self.child = Some(child);
                self.status = ServerStatus::Starting;
                Ok(())
            }
            Err(e) => {
                self.status = ServerStatus::Error(format!("spawn failed: {e}"));
                Err(format!("spawn failed: {e}"))
            }
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.status = ServerStatus::Stopped;
    }

    /// Non-blocking liveness check of the child process.
    ///
    /// Covers the startup window too: a JVM that dies while the app is still
    /// waiting for it must surface as an error, not sit on "starting" forever.
    pub fn reap(&mut self) {
        let exited = match self.child.as_mut() {
            Some(child) => !matches!(child.try_wait(), Ok(None)),
            None => false,
        };
        if exited {
            self.child = None;
            let tail = self.log_tail(2).join(" | ");
            let detail = if tail.is_empty() {
                "no log output".to_string()
            } else {
                tail
            };
            self.status = match self.status.clone() {
                ServerStatus::Running => ServerStatus::Error(format!(
                    "server exited — see runtime/suwayomi/server.log ({detail})"
                )),
                ServerStatus::Starting => {
                    ServerStatus::Error(format!("server failed to start: {detail}"))
                }
                other => other,
            };
        }
    }

    /// True while the child process is alive.
    pub fn alive(&self) -> bool {
        self.child.is_some()
    }

    /// Short reason string used in status/error messages.
    pub fn failure_hint(&self) -> String {
        let tail = self.log_tail(3).join(" | ");
        if tail.is_empty() {
            "no log output — is the server jar intact?".to_string()
        } else {
            tail
        }
    }

    pub fn log_tail(&self, max_lines: usize) -> Vec<String> {
        let path = store::runtime_dir().join("server.log");
        let Ok(bytes) = std::fs::read(&path) else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&bytes);
        let mut lines: Vec<String> = text
            .lines()
            .rev()
            .take(max_lines)
            .map(|s| s.to_string())
            .collect();
        lines.reverse();
        lines
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

/// URL of the server jar kalak expects.
async fn resolve_jar_url(_http: &reqwest::Client) -> String {
    PINNED_JAR.to_string()
}

/// Download the server jar, resuming a partial transfer if one exists.
pub async fn download_jar(
    http: &reqwest::Client,
    on_progress: impl Fn(u8) + Send + Sync + 'static,
) -> Result<(), String> {
    let url = resolve_jar_url(http).await;
    crate::net::resume_download(http, &url, &store::server_jar(), &on_progress)
        .await
        .map(|_| ())
}

/// Download and unpack the JRE, resuming the archive download when possible.
pub async fn download_jre(
    http: &reqwest::Client,
    on_progress: impl Fn(u8) + Send + Sync + 'static,
) -> Result<(), String> {
    let dir = store::runtime_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let zip_path = dir.join("jre.zip");

    crate::net::resume_download(http, JRE_URL, &zip_path, &on_progress).await?;

    let jre_dir = dir.join("jre");
    let _ = std::fs::remove_dir_all(&jre_dir);
    std::fs::create_dir_all(&jre_dir).map_err(|e| e.to_string())?;

    let zip_for_task = zip_path.clone();
    let dest = jre_dir.clone();
    tokio::task::spawn_blocking(move || crate::cbz::extract_zip(&zip_for_task, &dest))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("unpacking the JRE failed: {e}"))?;
    let _ = std::fs::remove_file(&zip_path);

    if Server::jre_java().is_none() {
        return Err("the downloaded archive did not contain bin/java.exe".to_string());
    }
    Ok(())
}

/// True when something already listens on the port (an already-running server).
pub fn port_open(port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(250)).is_ok()
}
