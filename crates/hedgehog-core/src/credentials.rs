//! Per-command GitHub HTTPS credentials. Git evaluates the URL match separately
//! for each credential request, including child fetches and nested submodules.

use std::process::Command;

// Git runs !-prefixed helpers through its shell (also shipped with Git for
// Windows). Keep this program constant. Neither the URL nor either credential
// becomes shell source. Only answer "get", never "store" or "erase".
const GITHUB_HELPER: &str = r#"credential.https://github.com.helper=!hedgehog() {
    test "$1" = get || return 0
    protocol= host=
    while IFS= read -r line; do
        case "$line" in
            '') break ;;
            protocol=[hH][tT][tT][pP][sS]) protocol=https ;;
            host=[gG][iI][tT][hH][uU][bB].[cC][oO][mM]|host=[gG][iI][tT][hH][uU][bB].[cC][oO][mM]:443) host=github.com ;;
            protocol=*|host=*|url=*) return 0 ;;
        esac
    done
    test "$protocol" = https && test "$host" = github.com || return 0
    printf 'username=%s\npassword=%s\n' "$HEDGEHOG_GITHUB_USER" "$HEDGEHOG_GITHUB_TOKEN"
}; hedgehog"#;

/// Call before appending the Git subcommand. Reset inherited helpers for
/// github.com only, so they cannot accidentally store the app's OAuth token.
pub(crate) fn configure_github(cmd: &mut Command, username: &str, token: &str) {
    if [username, token]
        .iter()
        .any(|s| s.is_empty() || s.contains(['\r', '\n', '\0']))
    {
        return;
    }
    cmd.args(["-c", "credential.https://github.com.helper=", "-c", GITHUB_HELPER])
        .env("HEDGEHOG_GITHUB_USER", username)
        .env("HEDGEHOG_GITHUB_TOKEN", token);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::Stdio;

    // "git credential fill" exercises Git's own matching without contacting a
    // remote. Isolate all test requests from the user's helpers and keychain.
    fn lookup(url: &str) -> String {
        let mut cmd = Command::new("git");
        cmd.current_dir(std::env::temp_dir())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                std::env::temp_dir().join("hedgehog-empty-test-config"),
            )
            .env("GIT_CONFIG_COUNT", "0")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "false")
            .args([
                "-c",
                "credential.helper=",
                "-c",
                "credential.helper=!fallback() { printf 'username=other\\npassword=fallback\\n'; }; fallback",
            ]);
        configure_github(&mut cmd, "dev", "dummy-$value");
        assert!(
            cmd.get_args()
                .all(|arg| !arg.to_string_lossy().contains("dummy-$value"))
        );
        let mut child = cmd
            .args(["credential", "fill"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "url={url}\n").unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{url}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn only_github_https_uses_the_application_helper() {
        for url in [
            "https://github.com/org/repo.git",
            "https://GitHub.com/org/repo.git",
            "https://github.com:443/org/repo.git",
            "https://user@github.com/org/repo.git",
        ] {
            let github = lookup(url);
            assert!(
                github.lines().any(|s| s == "password=dummy-$value"),
                "expected app helper for {url}, got: {github}"
            );
        }
        for url in [
            "https://git.example.org/org/repo.git",
            "https://github.com.example.org/org/repo.git",
            "https://enterprise.github.com/org/repo.git",
            "http://github.com/org/repo.git",
            "https://github.com:8443/org/repo.git",
            "https://github.com@other.example.org/org/repo.git",
        ] {
            let other = lookup(url);
            assert!(other.lines().any(|s| s == "password=fallback"), "{url}");
            assert!(!other.contains("dummy-$value"));
        }
    }

    #[test]
    fn invalid_credential_fields_are_never_injected() {
        for value in ["", "value\n", "value\r", "value\0"] {
            let mut cmd = Command::new("git");
            configure_github(&mut cmd, "dev", value);
            assert_eq!(cmd.get_args().count(), 0);
            assert_eq!(cmd.get_envs().count(), 0);
        }
    }
}
