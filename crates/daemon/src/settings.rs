//! [Claude] The settings of Web Fetch MCP on the browser machine.
//! [Claude] Each setting is taken from the environment variable of its name, else from the settings file `settings.env`
//! [Claude] in the state folder, which holds lines of the form `NAME=value`; deploy/settings.example.env is a template
//! [Claude] of it.
//! [Claude] The settings file holds the agent token, so it is refused while users other than its owner may read it.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

/// [Claude] Is the domain that the MCP server is served on, such as `web-fetch.example.com`.
pub const DOMAIN: &str = "WEB_FETCH_DOMAIN";

/// [Claude] Is the token with which the daemon signs in to the MCP server; the secret AGENT_TOKEN of the Worker.
pub const AGENT_TOKEN: &str = "WEB_FETCH_AGENT_TOKEN";

/// [Claude] Is the token of the API of Cloudflare, which only the deploy tool needs.
pub const CLOUDFLARE_API_TOKEN: &str = "CLOUDFLARE_API_TOKEN";

/// [Claude] Is the id of the Cloudflare account, which only the deploy tool needs.
pub const CLOUDFLARE_ACCOUNT_ID: &str = "CLOUDFLARE_ACCOUNT_ID";

/// [Claude] Returns the settings file in the state folder `state_dir`.
pub fn file(state_dir: &Path) -> PathBuf {
    state_dir.join("settings.env")
}

/// [Claude] Returns the setting `name`: the environment variable `name` when it is set, else the line of `name` in the
/// [Claude] settings file of `state_dir`, else nothing.
pub fn get(state_dir: &Path, name: &str) -> Result<Option<String>, String> {
    if let Ok(value) = std::env::var(name)
        && !value.trim().is_empty()
    {
        return Ok(Some(value.trim().to_string()));
    }
    from_file(&file(state_dir), name)
}

/// [Claude] Returns the setting `name` from the settings file `file`, or nothing when the file does not exist or has no
/// [Claude] value for it.
pub fn from_file(file: &Path, name: &str) -> Result<Option<String>, String> {
    let metadata = match std::fs::metadata(file) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!("The settings file {} can't be read: {e}", file.display()));
        }
    };
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "The settings file {0} may be read by other users, so it is not used. Make it readable by its owner only: chmod 600 {0}",
            file.display()
        ));
    }
    let text = std::fs::read_to_string(file).map_err(|e| format!("The settings file {} can't be read: {e}", file.display()))?;
    Ok(parse(&text, name))
}

/// [Claude] Returns the value of `name` in `text`, the content of a settings file: the last line `name=value`, with
/// [Claude] blank lines, lines starting with `#`, and quotes around the value left out.
fn parse(text: &str, name: &str) -> Option<String> {
    let mut found = None;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != name {
            continue;
        }
        let value = value.trim();
        let unquoted = ['"', '\''].iter().find_map(|q| value.strip_prefix(*q).and_then(|v| v.strip_suffix(*q))).unwrap_or(value);
        found = (!unquoted.is_empty()).then(|| unquoted.to_string());
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_found_by_its_name() {
        let text = "# A comment\n\nWEB_FETCH_DOMAIN = web-fetch.example.com\nWEB_FETCH_AGENT_TOKEN=\"abc def\"\nOTHER='x'\n";
        assert_eq!(parse(text, DOMAIN).as_deref(), Some("web-fetch.example.com"));
        assert_eq!(parse(text, AGENT_TOKEN).as_deref(), Some("abc def"));
        assert_eq!(parse(text, "OTHER").as_deref(), Some("x"));
        assert_eq!(parse(text, CLOUDFLARE_ACCOUNT_ID), None);
        assert_eq!(parse("WEB_FETCH_DOMAIN=\n", DOMAIN), None);
    }

    #[test]
    fn a_settings_file_that_others_may_read_is_refused() {
        let dir = crate::paths::temp_dir();
        let path = file(&dir);
        assert_eq!(from_file(&path, DOMAIN), Ok(None));
        std::fs::write(&path, "WEB_FETCH_DOMAIN=web-fetch.example.com\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(from_file(&path, DOMAIN).unwrap_err().contains("chmod 600"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(from_file(&path, DOMAIN).unwrap().as_deref(), Some("web-fetch.example.com"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
