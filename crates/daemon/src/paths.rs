//! [Claude] Where Web Fetch MCP keeps its things on the browser machine: the state folder (settings, log, socket),
//! [Claude] and the profile of its Chrome.

use std::path::{Path, PathBuf};

/// [Claude] Returns the home folder of the user.
pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn from_env(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// [Claude] Returns the state folder: WEB_FETCH_STATE_DIR, else ~/.web-fetch-mcp.
pub fn state_dir() -> PathBuf {
    from_env("WEB_FETCH_STATE_DIR").unwrap_or_else(|| home().join(".web-fetch-mcp"))
}

/// [Claude] Returns the profile folder of Chrome: WEB_FETCH_PROFILE_DIR, else ~/.local/share/web-fetch-mcp/chrome-profile.
/// [Claude] The profile is not in the state folder, because it holds the logins of the user rather than state of the
/// [Claude] daemon.
pub fn profile_dir() -> PathBuf {
    from_env("WEB_FETCH_PROFILE_DIR").unwrap_or_else(|| home().join(".local/share/web-fetch-mcp/chrome-profile"))
}

/// [Claude] Returns where the daemon listens: `daemon.sock` in the state folder.
pub fn socket_path(state_dir: &Path) -> String {
    state_dir.join("daemon.sock").to_string_lossy().into_owned()
}

/// [Claude] Returns the folder of the repository of Web Fetch MCP: the folder above this program that holds the
/// [Claude] Cargo.toml of the workspace (the program runs from target/release), else the repository it was built in.
pub fn repo_root() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let mut dir = exe.parent();
    while let Some(d) = dir {
        if std::fs::read_to_string(d.join("Cargo.toml")).is_ok_and(|t| t.contains("[workspace]")) {
            return d.to_path_buf();
        }
        dir = d.parent();
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// [Claude] Returns a new empty folder for a test.
#[doc(hidden)]
pub fn temp_dir() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "web-fetch-mcp-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a folder for the test can be made");
    dir
}
