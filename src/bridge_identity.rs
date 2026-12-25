use std::sync::OnceLock;

use sha2::{Digest, Sha256};

const BUILD_VERSION_PLACEHOLDER: &str = "__BRIDGE_BUILD_VERSION__";
const SCRIPT_SHA_PLACEHOLDER: &str = "__BRIDGE_SCRIPT_SHA256__";
use crate::install::{EMBEDDED_EEL2_BRIDGE as EMBEDDED_EEL2, EMBEDDED_LUA_BRIDGE as EMBEDDED_LUA};

pub fn sha256_hex_prefix(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    digest
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

pub fn expected_lua_sha256_prefix() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| sha256_hex_prefix(EMBEDDED_LUA.as_bytes()))
        .as_str()
}

pub fn expected_eel2_sha256_prefix() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| sha256_hex_prefix(EMBEDDED_EEL2.as_bytes()))
        .as_str()
}

pub fn stamped_lua_bridge() -> &'static str {
    static SRC: OnceLock<String> = OnceLock::new();
    SRC.get_or_init(|| {
        EMBEDDED_LUA
            .replace(BUILD_VERSION_PLACEHOLDER, env!("CARGO_PKG_VERSION"))
            .replace(SCRIPT_SHA_PLACEHOLDER, expected_lua_sha256_prefix())
    })
    .as_str()
}

fn render_eel2_bridge(root_override: Option<&std::path::Path>) -> String {
    // Normalize CRLF from Windows checkout (autocrlf) so root replacement is line-ending independent.
    let base = EMBEDDED_EEL2
        .replace(BUILD_VERSION_PLACEHOLDER, env!("CARGO_PKG_VERSION"))
        .replace(SCRIPT_SHA_PLACEHOLDER, expected_eel2_sha256_prefix())
        .replace("\r\n", "\n");
    match root_override {
        Some(dir) => {
            let main_dir = dir.to_string_lossy().replace('\\', "/");
            let eel2_dir = format!("{}/adapters/eel2", main_dir.trim_end_matches('/'));
            let old_main = "strcpy(#main_root, #res_dir);\nstrcat(#main_root, \"/Scripts/reaper_unified_bridge_data\");";
            let old_root = "strcpy(#root_p, #main_root);\nstrcat(#root_p, \"/adapters/eel2\");";
            assert!(base.contains(old_main) && base.contains(old_root));
            base.replace(old_main, &format!("strcpy(#main_root, \"{main_dir}\");"))
                .replace(old_root, &format!("strcpy(#root_p, \"{eel2_dir}\");"))
        }
        None => base,
    }
}

pub fn stamped_eel2_bridge() -> &'static str {
    static SRC: OnceLock<String> = OnceLock::new();
    SRC.get_or_init(|| {
        render_eel2_bridge(
            std::env::var_os("REAPER_UNIFIED_BRIDGE_DIR")
                .map(std::path::PathBuf::from)
                .as_deref(),
        )
    })
    .as_str()
}

pub fn classify_bridge(
    running_sha: Option<&str>,
    expected_sha: &str,
    alive: bool,
) -> (&'static str, bool) {
    if !alive {
        return ("not_running", false);
    }
    match running_sha {
        Some(sha) if sha == expected_sha => ("matched", false),
        Some(_) => ("hash_mismatch", true),
        None => ("legacy_unversioned", true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eel2_root_override_stamps_custom_bridge_root_when_env_dir_set() {
        let s = render_eel2_bridge(Some(std::path::Path::new("C:/custom bridge_data")));
        assert!(
            s.contains(r#"strcpy(#main_root, "C:/custom bridge_data");"#),
            "{s}"
        );
        assert!(
            s.contains(r#"strcpy(#root_p, "C:/custom bridge_data/adapters/eel2");"#),
            "{s}"
        );
        assert!(!s.contains("strcpy(#main_root, #res_dir);"));
        let def = render_eel2_bridge(None);
        assert!(
            def.contains("strcpy(#main_root, #res_dir);"),
            "default keeps GetResourcePath() root"
        );
        assert!(
            s.contains(expected_eel2_sha256_prefix()),
            "reported sha stays template hash"
        );
    }

    #[test]
    fn templates_have_unique_placeholders_and_stamped_scripts_contain_expected_identity() {
        for (tpl, expected) in [
            (EMBEDDED_LUA, expected_lua_sha256_prefix()),
            (EMBEDDED_EEL2, expected_eel2_sha256_prefix()),
        ] {
            assert_eq!(tpl.matches(BUILD_VERSION_PLACEHOLDER).count(), 1);
            assert_eq!(tpl.matches(SCRIPT_SHA_PLACEHOLDER).count(), 1);
            assert_eq!(expected.len(), 12);
            assert!(
                expected
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            );
            assert_ne!(expected, "000000000000");
        }
        for stamped in [stamped_lua_bridge(), stamped_eel2_bridge()] {
            assert!(!stamped.contains(BUILD_VERSION_PLACEHOLDER));
            assert!(!stamped.contains(SCRIPT_SHA_PLACEHOLDER));
            assert!(stamped.contains(env!("CARGO_PKG_VERSION")));
        }
        assert!(stamped_lua_bridge().contains(expected_lua_sha256_prefix()));
        assert!(stamped_eel2_bridge().contains(expected_eel2_sha256_prefix()));
    }

    #[test]
    fn sha256_prefix_matches_known_nist_vector() {
        assert_eq!(sha256_hex_prefix(b"abc"), "ba7816bf8f01");
    }

    #[test]
    fn classify_bridge_distinguishes_matched_mismatch_legacy_and_dead() {
        assert_eq!(
            classify_bridge(Some("abc"), "abc", false),
            ("not_running", false)
        );
        assert_eq!(
            classify_bridge(Some("abc"), "abc", true),
            ("matched", false)
        );
        assert_eq!(
            classify_bridge(Some("old"), "abc", true),
            ("hash_mismatch", true)
        );
        assert_eq!(
            classify_bridge(None, "abc", true),
            ("legacy_unversioned", true)
        );
        assert_eq!(classify_bridge(None, "abc", false), ("not_running", false));
    }
}
