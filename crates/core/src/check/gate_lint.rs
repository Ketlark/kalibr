use std::collections::BTreeSet;

use crate::check::{CheckFinding, Severity};
use crate::config::{CONFIG_FILE_NAME, ProjectConfig};

pub(super) fn check_gate(config: &ProjectConfig, findings: &mut Vec<CheckFinding>) {
    let Some(gate) = &config.gate else {
        findings.push(CheckFinding::new(
            "gate_missing",
            Severity::Error,
            "[gate]",
            format!("no `[gate]` configured in `{CONFIG_FILE_NAME}`"),
            "add `[gate]` with `command = \"...\"` in `.delivery.toml`",
        ));
        return;
    };

    for token in find_malformed_gate_placeholders(&gate.command) {
        findings.push(CheckFinding::new(
            "gate_placeholder_malformed",
            Severity::Warn,
            token.clone(),
            format!(
                "unsupported placeholder `{token}` in `[gate].command`; only `{{{{base}}}}` is expanded"
            ),
            format!(
                "replace `{token}` with `{{{{base}}}}` or confirm it is intended for the shell command"
            ),
        ));
    }
}

/// `{{` plus the first whitespace-delimited word of `chunk`.
fn unclosed_token(chunk: &str) -> String {
    let len = chunk.find(char::is_whitespace).unwrap_or(chunk.len());
    format!("{{{{{}", &chunk[..len])
}

fn find_malformed_gate_placeholders(command: &str) -> Vec<String> {
    let mut malformed = BTreeSet::new();
    let mut rest = command;
    while let Some(start) = rest.find("{{") {
        let after_open = &rest[start + 2..];
        match (after_open.find("}}"), after_open.find("{{")) {
            // A well-formed `{{...}}`: only `{{base}}` is expanded.
            (Some(end), next_open) if next_open.is_none_or(|open| end < open) => {
                let token = format!("{{{{{}}}}}", &after_open[..end]);
                if token != "{{base}}" {
                    malformed.insert(token);
                }
                rest = &after_open[end + 2..];
            }
            // Unclosed `{{` followed by another `{{`.
            (_, Some(open)) => {
                malformed.insert(unclosed_token(&after_open[..open]));
                rest = &after_open[open..];
            }
            // Unclosed `{{` through the end of the command.
            (_, None) => {
                malformed.insert(unclosed_token(after_open));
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
