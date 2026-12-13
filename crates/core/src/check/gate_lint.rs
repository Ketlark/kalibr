use std::collections::BTreeSet;

use crate::check::{CheckFinding, Severity};
use crate::config::{CONFIG_FILE_NAME, ProjectConfig};

pub(super) fn check_gate(config: &ProjectConfig, findings: &mut Vec<CheckFinding>) {
    let Some(gate) = &config.gate else {
        findings.push(CheckFinding {
            code: "gate_missing".to_string(),
            severity: Severity::Error,
            subject: "[gate]".to_string(),
            message: format!("no `[gate]` configured in `{CONFIG_FILE_NAME}`"),
            fix_hint: Some("add `[gate]` with `command = \"...\"` in `.delivery.toml`".to_string()),
        });
        return;
    };

    for token in find_malformed_gate_placeholders(&gate.command) {
        findings.push(CheckFinding {
            code: "gate_placeholder_malformed".to_string(),
            severity: Severity::Warn,
            subject: token.clone(),
            message: format!(
                "unsupported placeholder `{token}` in `[gate].command`; only `{{{{base}}}}` is expanded"
            ),
            fix_hint: Some(format!(
                "replace `{token}` with `{{{{base}}}}` or confirm it is intended for the shell command"
            )),
        });
    }
}

fn find_malformed_gate_placeholders(command: &str) -> Vec<String> {
    let mut malformed = BTreeSet::new();
    let mut rest = command;
    while let Some(start) = rest.find("{{") {
        let after_open = &rest[start + 2..];
        let next_close = after_open.find("}}");
        let next_open = after_open.find("{{");
        match (next_close, next_open) {
            (Some(end), None) => {
                let token = format!("{{{{{}}}}}", &after_open[..end]);
                if token != "{{base}}" {
                    malformed.insert(token);
                }
                rest = &after_open[end + 2..];
            }
            (Some(end), Some(open)) if end < open => {
                let token = format!("{{{{{}}}}}", &after_open[..end]);
                if token != "{{base}}" {
                    malformed.insert(token);
                }
                rest = &after_open[end + 2..];
            }
            (_, Some(open)) => {
                let chunk = &after_open[..open];
                let len = chunk.find(char::is_whitespace).unwrap_or(chunk.len());
                malformed.insert(format!("{{{{{}", &chunk[..len]));
                rest = &after_open[open..];
            }
            (None, None) => {
                let len = after_open
                    .find(char::is_whitespace)
                    .unwrap_or(after_open.len());
                malformed.insert(format!("{{{{{}", &after_open[..len]));
                break;
            }
        }
    }
    malformed.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_placeholder_detector_catches_bad_and_unterminated_tokens() {
        assert!(find_malformed_gate_placeholders("cargo test --workspace").is_empty());
        assert!(find_malformed_gate_placeholders("git diff {{base}}..HEAD").is_empty());
        assert_eq!(
            find_malformed_gate_placeholders("git diff {{base_branch}}..HEAD && echo {{ base }}"),
            vec!["{{ base }}".to_string(), "{{base_branch}}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("echo {{foo}} {{foo}} {{}}"),
            vec!["{{foo}}".to_string(), "{{}}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("git diff {{base}"),
            vec!["{{base}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("git diff {{base} && echo {{base}}"),
            vec!["{{base}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("git diff {{base} && echo {{other}}"),
            vec!["{{base}".to_string(), "{{other}}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("echo {{"),
            vec!["{{".to_string()]
        );
        // Empty and multi-char tokens followed immediately by another token exercise `end + 2`
        // for both `end == 0` (underflow on `-`) and `end > 2` (overshoot on `*`).
        assert_eq!(
            find_malformed_gate_placeholders("echo {{}} {{foo}}"),
            vec!["{{foo}}".to_string(), "{{}}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("echo {{abcd}}{{foo}}"),
            vec!["{{abcd}}".to_string(), "{{foo}}".to_string()]
        );
    }
}
