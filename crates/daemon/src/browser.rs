//! [Claude] The one Chrome of the daemon: started as a child of the daemon with a profile of its own, driven through
//! [Claude] the pipe of `--remote-debugging-pipe`, so that no debugging port is open to other programs or to pages.

use crate::cdp::Cdp;
use crate::log_file::Log;
use serde_json::json;
use std::fs::File;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// [Claude] The most tabs that load at once: the browser machine has 2 cores, and a third page would only slow the other two.
pub const MAX_TABS: usize = 2;
/// [Claude] How long a call waits for its turn while `MAX_TABS` pages load.
/// [Claude] The Worker waits 90 s for the answer, and a page may take up to its time limit of 30 s once it has its turn,
/// [Claude] so a call that has waited 45 s answers that the browser machine is busy, rather than letting the Worker give up on it.
pub const TURN_WAIT: Duration = Duration::from_secs(45);
/// [Claude] How long the daemon waits before starting Chrome again after it exited, so that a Chrome that keeps failing
/// [Claude] at its start doesn't keep the browser machine busy.
const RESTART_DELAY: Duration = Duration::from_secs(5);

pub struct BrowserOptions {
    /// [Claude] The program of Chrome, `google-chrome` unless the environment variable WEB_FETCH_CHROME names another.
    pub chrome: PathBuf,
    pub profile_dir: PathBuf,
    /// [Claude] Whether Chrome runs without a window, which only the tests do: the daemon runs Chrome headed on its
    /// [Claude] virtual screen, because sites take a headless Chrome for a bot more often.
    pub headless: bool,
    /// [Claude] Whether the daemon starts Chrome again whenever it exits, as the daemon does, rather than only at the
    /// [Claude] next call, as the command line and the tests do.
    pub keep_running: bool,
    /// [Claude] Where the output of Chrome goes; nowhere when not given.
    pub chrome_log: Option<PathBuf>,
}

impl BrowserOptions {
    /// [Claude] Returns the program of Chrome: WEB_FETCH_CHROME, else `google-chrome`.
    pub fn default_chrome() -> PathBuf {
        match std::env::var_os("WEB_FETCH_CHROME") {
            Some(chrome) if !chrome.is_empty() => PathBuf::from(chrome),
            _ => PathBuf::from("google-chrome"),
        }
    }
}

struct Running {
    cdp: Arc<Cdp>,
    pid: i32,
}

/// [Claude] Represents the Chrome of the daemon, started at the first need, and the turns of the calls that use it.
pub struct Browser {
    options: BrowserOptions,
    running: Mutex<Option<Running>>,
    tabs: Mutex<usize>,
    tab_freed: Condvar,
    log: Log,
}

/// [Claude] Represents the turn of one call to load a page; the turn ends when this is dropped.
pub struct Turn<'a> {
    browser: &'a Browser,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.browser.tabs.lock().unwrap() -= 1;
        self.browser.tab_freed.notify_one();
    }
}

impl Browser {
    pub fn new(options: BrowserOptions, log: Log) -> Arc<Browser> {
        Arc::new(Browser { options, running: Mutex::new(None), tabs: Mutex::new(0), tab_freed: Condvar::new(), log })
    }

    /// [Claude] Waits for a turn to load a page, at most `TURN_WAIT`.
    pub fn turn(&self) -> Result<Turn<'_>, String> {
        let deadline = Instant::now() + TURN_WAIT;
        let mut tabs = self.tabs.lock().unwrap();
        while *tabs >= MAX_TABS {
            let now = Instant::now();
            if now >= deadline {
                return Err(format!(
                    "The browser machine is busy loading other pages and this page didn't get its turn within {} seconds.",
                    TURN_WAIT.as_secs()
                ));
            }
            tabs = self.tab_freed.wait_timeout(tabs, deadline - now).unwrap().0;
        }
        *tabs += 1;
        Ok(Turn { browser: self })
    }

    /// [Claude] Returns whether Chrome runs.
    pub fn is_running(&self) -> bool {
        self.running.lock().unwrap().as_ref().is_some_and(|r| !r.cdp.closed())
    }

    /// [Claude] Returns the connection to Chrome, starting Chrome first if it doesn't run.
    pub fn cdp(self: &Arc<Self>) -> Result<Arc<Cdp>, String> {
        let mut running = self.running.lock().unwrap();
        if let Some(r) = running.as_ref()
            && !r.cdp.closed()
        {
            return Ok(r.cdp.clone());
        }
        let started = self.start()?;
        let cdp = started.cdp.clone();
        *running = Some(started);
        Ok(cdp)
    }

    fn start(self: &Arc<Self>) -> Result<Running, String> {
        let options = &self.options;
        std::fs::create_dir_all(&options.profile_dir)
            .map_err(|e| format!("The profile folder of Chrome can't be made ({}): {e}", options.profile_dir.display()))?;
        // [Claude] Make the profile folder owner-only, because the profile holds the cookies of the logins of the user in
        // [Claude] plain form (`--password-store=basic`).
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&options.profile_dir, std::fs::Permissions::from_mode(0o700));
        let (chrome_reads, we_write) = pipe()?;
        let (we_read, chrome_writes) = pipe()?;
        let mut command = Command::new(&options.chrome);
        command
            .arg(format!("--user-data-dir={}", options.profile_dir.display()))
            .arg("--remote-debugging-pipe")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            // [Claude] Keep the logins of the profile out of the GNOME keyring, which is locked after every reboot.
            .arg("--password-store=basic")
            // [Claude] Make `navigator.webdriver` false, which `--remote-debugging-pipe` alone leaves true.
            .arg("--disable-blink-features=AutomationControlled");
        if options.headless {
            command.arg("--headless=new");
        }
        command.arg("about:blank").stdin(Stdio::null()).stdout(Stdio::null());
        match &options.chrome_log {
            Some(file) => {
                let file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(file)
                    .map_err(|e| format!("The log of Chrome can't be opened ({}): {e}", file.display()))?;
                command.stderr(file);
            }
            None => {
                command.stderr(Stdio::null());
            }
        }
        let (read_fd, write_fd) = (raw(&chrome_reads), raw(&chrome_writes));
        // SAFETY: [Claude] Only async-signal-safe calls (fcntl, dup2) run between fork and exec.
        unsafe {
            command.pre_exec(move || {
                // [Claude] Move both ends above 4 first, because either may itself be descriptor 3 or 4 and would then
                // [Claude] be overwritten by the first dup2.
                let high_read = check(libc::fcntl(read_fd, libc::F_DUPFD_CLOEXEC, 10))?;
                let high_write = check(libc::fcntl(write_fd, libc::F_DUPFD_CLOEXEC, 10))?;
                check(libc::dup2(high_read, 3))?;
                check(libc::dup2(high_write, 4))?;
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|e| format!("Chrome can't be started ({}): {e}", options.chrome.display()))?;
        drop(chrome_reads);
        drop(chrome_writes);
        let pid = child.id() as i32;
        let cdp = Cdp::new(File::from(we_write), File::from(we_read));
        (self.log)(&format!("Chrome started (process {pid})"));
        let browser = Arc::downgrade(self);
        std::thread::spawn(move || {
            let status = child.wait();
            let Some(browser) = browser.upgrade() else { return };
            (browser.log)(&format!("Chrome exited ({})", status.map_or_else(|e| e.to_string(), |s| s.to_string())));
            if browser.options.keep_running {
                std::thread::sleep(RESTART_DELAY);
                if let Err(e) = browser.cdp() {
                    (browser.log)(&e);
                }
            }
        });
        // [Claude] Refuse downloads, because the tool only reads pages, and an address that downloads a file would
        // [Claude] otherwise leave the file in the Downloads folder of the user.
        let _ = cdp.call(None, "Browser.setDownloadBehavior", json!({ "behavior": "deny" }), Duration::from_secs(10));
        Ok(Running { cdp, pid })
    }

    /// [Claude] Ends Chrome: asks it to close, and kills it if it is still there after a few seconds.
    pub fn shutdown(&self) {
        let Some(running) = self.running.lock().unwrap().take() else { return };
        let _ = running.cdp.call(None, "Browser.close", json!({}), Duration::from_secs(5));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !running.cdp.closed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        if !running.cdp.closed() {
            // SAFETY: [Claude] kill has no memory effects; the process id is that of the child started above.
            unsafe { libc::kill(running.pid, libc::SIGKILL) };
        }
    }
}

fn pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0; 2];
    // SAFETY: [Claude] fds has room for the two descriptors that pipe2 writes.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(format!("A pipe to Chrome can't be made: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: [Claude] pipe2 succeeded, so both descriptors are open and owned by nobody else.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn raw(fd: &OwnedFd) -> i32 {
    use std::os::fd::AsRawFd as _;
    fd.as_raw_fd()
}

fn check(result: i32) -> std::io::Result<i32> {
    if result < 0 { Err(std::io::Error::last_os_error()) } else { Ok(result) }
}
