#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn test_decide_table() {
        let mut config: Config = toml::from_str(
            r#"
            [[rules]]
            name = "mcp"
            patterns = ["mcp"]
            grace = 60
            evidence = ["dead_session", "live_session", "own_session"]
            require_stdin_orphaned = true

            [[rules]]
            name = "dev"
            patterns = ["vite"]
            grace = 86400
            evidence = ["dead_session", "live_session"]
            kill_when_cwd_deleted = true
            report_in_git_checkout = true
            "#,
        )
        .expect("parse rules");

        let report_only = Verdict::Announce {
            kill_after_secs: None,
        };
        let git = Cwd::Present { in_git: true };
        let outside_git = Cwd::Present { in_git: false };
        let deleted = |streak, secs| Cwd::Deleted { streak, secs };
        for (index, awake_secs, cwd, stdin, expected) in [
            (0, 999, Cwd::NotChecked, Stdin::Connected, report_only),
            (0, 999, Cwd::NotChecked, Stdin::Unknown, report_only),
            (0, 59, Cwd::NotChecked, Stdin::Orphaned, Verdict::Wait),
            (0, 60, Cwd::NotChecked, Stdin::Orphaned, Verdict::Kill),
            (1, 120, deleted(1, 120), Stdin::NotChecked, Verdict::Wait),
            (1, 100000, deleted(2, 59), Stdin::NotChecked, Verdict::Wait),
            (1, 120, deleted(2, 60), Stdin::NotChecked, Verdict::Kill),
            (1, 100000, Cwd::Unknown, Stdin::NotChecked, report_only),
            (1, 1000000, git, Stdin::NotChecked, report_only),
            (
                1,
                100,
                outside_git,
                Stdin::NotChecked,
                Verdict::Announce {
                    kill_after_secs: Some(86300),
                },
            ),
            (1, 86400, outside_git, Stdin::NotChecked, Verdict::Kill),
        ] {
            let facts = Facts {
                awake_secs,
                cwd,
                stdin,
            };
            assert_eq!(
                decide(&config.rules[index], &facts),
                expected,
                "{awake_secs}s, {cwd:?}, {stdin:?}"
            );
        }

        config.without_grace();
        for (cwd, expected) in [(deleted(1, 0), Verdict::Kill), (git, report_only)] {
            let facts = Facts {
                awake_secs: 0,
                cwd,
                stdin: Stdin::NotChecked,
            };
            assert_eq!(decide(&config.rules[1], &facts), expected);
        }
    }
}
use crate::config::Rule;
use serde::Serialize;

pub const ANNOUNCE_MIN_GRACE: u64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Cwd {
    NotChecked,
    Present { in_git: bool },
    Deleted { streak: u32, secs: u64 },
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stdin {
    NotChecked,
    Orphaned,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Connected,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Other,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Wait,
    Announce { kill_after_secs: Option<u64> },
    Kill,
}

pub struct Facts {
    pub awake_secs: u64,
    pub cwd: Cwd,
    pub stdin: Stdin,
}

pub fn decide(rule: &Rule, facts: &Facts) -> Verdict {
    let report_only = Verdict::Announce {
        kill_after_secs: None,
    };
    if rule.require_stdin_orphaned && facts.stdin != Stdin::Orphaned {
        return report_only;
    }

    match facts.cwd {
        Cwd::Deleted { streak, secs } if rule.kill_when_cwd_deleted => {
            return if rule.grace_cwd_deleted == 0 || (streak >= 2 && secs >= rule.grace_cwd_deleted)
            {
                Verdict::Kill
            } else {
                Verdict::Wait
            };
        }
        Cwd::Unknown if rule.kill_when_cwd_deleted || rule.report_in_git_checkout => {
            return report_only;
        }
        Cwd::Present { in_git: true } if rule.report_in_git_checkout => return report_only,
        _ => {}
    }

    if facts.awake_secs >= rule.grace {
        Verdict::Kill
    } else if rule.grace >= ANNOUNCE_MIN_GRACE {
        Verdict::Announce {
            kill_after_secs: Some(rule.grace - facts.awake_secs),
        }
    } else {
        Verdict::Wait
    }
}
