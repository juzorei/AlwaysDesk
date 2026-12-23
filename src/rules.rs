//! Approval rule matching: glob patterns evaluated against each tool's target
//! string (a shell command, a file path, a URL, or a task title).

use crate::db::Rule;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Block,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Allow => "allow",
            Decision::Ask => "ask",
            Decision::Block => "block",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation {
    pub decision: Decision,
    pub matched_rule: Option<Rule>,
    pub target: String,
}

/// Case-insensitive glob match supporting `*` (any sequence) and `?` (one character).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star: Option<usize> = None;
    let mut star_match = 0usize;

    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = Some(pi);
            star_match = ti;
            pi += 1;
        } else if let Some(star_index) = star {
            pi = star_index + 1;
            star_match += 1;
            ti = star_match;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

type RuleScore = (u8, u8, usize, i64);

fn specificity(rule: &Rule, tool: &str) -> RuleScore {
    let exact_tool = if rule.tool == "*" {
        0
    } else if rule.tool.eq_ignore_ascii_case(tool) {
        2
    } else {
        u8::MAX
    };
    let exact_pattern = if rule.pattern.contains(['*', '?']) {
        0
    } else {
        1
    };
    let literal_chars = rule
        .pattern
        .chars()
        .filter(|ch| !matches!(ch, '*' | '?'))
        .count();
    (exact_tool, exact_pattern, literal_chars, rule.id)
}

/// Pick the most specific matching rule. Exact tool matches beat wildcard tool
/// rules, exact patterns beat globs, and longer literal patterns beat shorter
/// ones. Newer rules win remaining ties. No match defaults to `ask`.
pub fn evaluate(rules: &[Rule], tool: &str, target: &str) -> Evaluation {
    let mut best: Option<(&Rule, RuleScore)> = None;
    for rule in rules {
        if rule.tool != "*" && !rule.tool.eq_ignore_ascii_case(tool) {
            continue;
        }
        if !glob_match(&rule.pattern, target) {
            continue;
        }
        let score = specificity(rule, tool);
        if best.is_none() || score > best.unwrap().1 {
            best = Some((rule, score));
        }
    }
    match best {
        Some((rule, _)) => {
            let decision = match rule.decision.as_str() {
                "allow" => Decision::Allow,
                "block" => Decision::Block,
                _ => Decision::Ask,
            };
            Evaluation {
                decision,
                matched_rule: Some(rule.clone()),
                target: target.to_string(),
            }
        }
        None => Evaluation {
            decision: Decision::Ask,
            matched_rule: None,
            target: target.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: i64, tool: &str, pattern: &str, decision: &str) -> Rule {
        Rule {
            id,
            tool: tool.to_string(),
            pattern: pattern.to_string(),
            decision: decision.to_string(),
            note: String::new(),
            created_at: 0,
        }
    }

    #[test]
    fn glob_matches_wildcards_and_is_case_insensitive() {
        assert!(glob_match("*", "anything"));
        assert!(glob_match("rm -rf *", "RM -RF /tmp/foo"));
        assert!(glob_match("*.txt", "notes.TXT"));
        assert!(glob_match("git ?tatus", "git status"));
        assert!(!glob_match("git ?tatus", "git statuss"));
        assert!(!glob_match("rm -rf *", "echo rm -rf /tmp"));
        assert!(glob_match("fetch_url", "fetch_url"));
        assert!(!glob_match("fetch_url", "fetch_urls"));
    }

    #[test]
    fn exact_tool_and_longer_pattern_win() {
        let rules = vec![
            rule(1, "shell", "*", "ask"),
            rule(2, "shell", "git *", "allow"),
            rule(3, "shell", "rm -rf *", "block"),
            rule(4, "*", "git status", "block"),
        ];
        assert_eq!(
            evaluate(&rules, "shell", "git status").decision,
            Decision::Allow
        );
        assert_eq!(
            evaluate(&rules, "shell", "rm -rf /").decision,
            Decision::Block
        );
        assert_eq!(evaluate(&rules, "shell", "ls").decision, Decision::Ask);
        assert_eq!(
            evaluate(&rules, "write_file", "notes/a.md").decision,
            Decision::Ask
        );
        assert_eq!(
            evaluate(&rules, "write_file", "git status").decision,
            Decision::Block
        );
    }

    #[test]
    fn exact_pattern_beats_glob_even_with_more_literals() {
        let rules = vec![
            rule(1, "shell", "git status --short*", "block"),
            rule(2, "shell", "git status --short", "allow"),
        ];
        assert_eq!(
            evaluate(&rules, "shell", "git status --short").decision,
            Decision::Allow
        );
        // The glob still matches longer commands where the exact rule does not.
        assert_eq!(
            evaluate(&rules, "shell", "git status --short --branch").decision,
            Decision::Block
        );
    }

    #[test]
    fn no_match_defaults_to_ask_and_newer_rule_breaks_ties() {
        let rules = vec![
            rule(1, "shell", "echo *", "allow"),
            rule(2, "shell", "echo *", "block"),
        ];
        assert_eq!(
            evaluate(&rules, "shell", "echo hi").decision,
            Decision::Block
        );
        let eval = evaluate(&rules, "unknown_tool", "x");
        assert_eq!(eval.decision, Decision::Ask);
        assert!(eval.matched_rule.is_none());
    }
}
