//! Review depth only. Nothing here authorizes a merge.
use serde::{Deserialize, Serialize};

use super::review::RiskClass;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    #[default]
    Standard,
    Thorough,
    Deep,
}

/// Version covers fixed thresholds, path conventions and content rules.
pub const POLICY_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trigger {
    pub tier: Tier,
    pub rule: String,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub tier: Tier,
    pub triggers: Vec<Trigger>,
}

impl Selection {
    fn record(&mut self, tier: Tier, rule: &str, paths: &[String]) {
        self.tier = self.tier.max(tier);
        self.triggers.push(Trigger {
            tier,
            rule: rule.into(),
            paths: paths.to_vec(),
        });
    }

    /// Retain preceding reasons even on escalation.
    pub fn reviewer_risk(&mut self, risk: RiskClass) {
        let floor = match risk {
            RiskClass::Security => Tier::Deep,
            RiskClass::DependencyBump
            | RiskClass::Logic
            | RiskClass::Protocol
            | RiskClass::PublicApi => Tier::Thorough,
            RiskClass::Documentation | RiskClass::MechanicalRename | RiskClass::TestOnly => {
                Tier::Standard
            }
        };
        self.record(floor, &format!("reviewer: {risk:?}"), &[]);
    }
}

#[derive(Default, Debug)]
pub(super) struct Change {
    pub paths: Vec<String>,
    pub unusual_mode: bool,
    pub binary: bool,
    pub exact_rename: bool,
    pub new_file: bool,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

fn sensitive(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    [
        "auth",
        "billing",
        "invoice",
        "payment",
        "stripe",
        "permission",
        "access_control",
        "access-control",
        "access control",
        "login",
        "logout",
        "sign_in",
        "sign-in",
        "sign in",
        "acl.",
        "ssn",
        "medical",
        "health_data",
        "customer data",
        "personal_data",
        "user_data",
        "accesscontrol",
        "api_key",
        "api-key",
        "apikey",
        "api key",
        "ssh/",
        "sudoers",
        "iam/",
        "policy.json",
        "passwd",
        "totp",
        "mfa",
        "grant access",
        "credential",
        "password",
        "secret",
        "token",
        "private key",
        "private_key",
        "security",
        "sensitive",
        "personal data",
        "user data",
        "privacy",
        "pii",
        "migration",
        "migrate",
        "concurren",
        "thread",
        "mutex",
        "semaphore",
        "rwlock",
        "atomic",
        "race condition",
        "deadlock",
        "synchroniz",
        "parallel",
        "session",
        "encrypt",
        "oauth",
        "jwt",
        "rbac",
        "acl/",
        "cookie",
        "webhook",
        "cors",
        "csrf",
        "tls",
        "certificates",
        ".env",
        ".github/workflows/",
        ".github/codeowners",
        ".gitmodules",
        ".gitlab-ci",
        "/.ssh/",
    ]
    .iter()
    .any(|word| lower.contains(word))
}

fn special(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name,
        "cargo.toml"
            | "package.json"
            | "go.mod"
            | "go.sum"
            | "pyproject.toml"
            | "pom.xml"
            | "requirements.txt"
            | "agents.md"
            | "claude.md"
            | "gemini.md"
            | "skill.md"
            | "makefile"
            | "dockerfile"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "copilot-instructions.md"
            | "manifest.json"
    ) || name.ends_with(".lock")
        || name.contains("lockfile")
        || name.contains("-lock.")
        || name.ends_with(".lockb")
        || path.starts_with('.')
        || path.contains("/.")
        || path.contains("instructions")
}

fn docs(p: &str) -> bool {
    p.ends_with(".md")
        || p.ends_with(".rst")
        || p.ends_with(".adoc")
        || (p.starts_with("docs/") && p.ends_with(".txt"))
}
fn test(p: &str) -> bool {
    let name = p.rsplit('/').next().unwrap_or(p);
    p.split('/')
        .any(|c| matches!(c, "tests" | "test" | "__tests__"))
        || name.starts_with("test_")
        || name.ends_with("_test.go")
        || name.ends_with("_test.py")
        || name.contains(".test.")
        || name.contains(".spec.")
}

/// Caller must supply a complete nonempty diff.
pub(super) fn select(changes: &[Change], requirements: &str, minimum: Tier) -> Selection {
    use Tier::*;
    let mut result = Selection {
        tier: Standard,
        triggers: Vec::new(),
    };
    if sensitive(requirements) {
        result.record(Deep, "sensitive requirements", &[]);
    }
    let lower = requirements.to_ascii_lowercase();
    if [
        "runtime",
        "behavior change",
        "weaken",
        "remove assertion",
        "disable test",
        "manifest",
        "lockfile",
        "interacting",
    ]
    .iter()
    .any(|word| lower.contains(word))
    {
        result.record(Thorough, "behavioral requirements", &[]);
    }
    let mut lines = 0;
    for c in changes {
        let paths = &c.paths;
        lines += c.added.len() + c.removed.len();
        let names: Vec<_> = paths.iter().map(|p| p.to_ascii_lowercase()).collect();
        if names.iter().any(|p| sensitive(p)) {
            result.record(Deep, "sensitive path", paths);
        }
        if c.added.iter().chain(&c.removed).any(|line| sensitive(line)) {
            result.record(Deep, "sensitive changed lines", paths);
        }
        if c.binary {
            result.record(Deep, "binary hides changed lines", paths);
        }
        if c.unusual_mode {
            result.record(Thorough, "nonregular mode", paths);
        }
        if names.iter().any(|p| special(p)) {
            result.record(Thorough, "manifest or instructions", paths);
        } else if names.iter().all(|p| docs(p)) {
            result.record(Standard, "documentation", paths);
        } else if names.iter().all(|p| test(p)) {
            // Deletions include replacement of a strong assertion with a weaker one.
            let weakening = !c.new_file
                || c.added.is_empty()
                || !c.removed.is_empty()
                || c.added.iter().any(|s| {
                    let line = s.to_ascii_lowercase();
                    [
                        "skip",
                        "ignore",
                        "xfail",
                        "disabled",
                        ".only(",
                        "todo!",
                        "return",
                        "allow_failure",
                        "cfg(",
                        "@disable",
                    ]
                    .iter()
                    .any(|v| line.contains(v))
                });
            if weakening {
                result.record(Thorough, "possible test weakening", paths);
            } else {
                result.record(Standard, "new test file", paths);
            }
        } else if c.exact_rename && !names.iter().any(|p| test(p) || docs(p)) {
            result.record(Standard, "unchanged mechanical rename", paths);
        } else {
            result.record(Thorough, "runtime or ambiguous", paths);
        }
    }
    let paths: Vec<_> = changes
        .iter()
        .flat_map(|c| c.paths.iter().cloned())
        .collect();
    if changes.len() > 20 || lines > 500 {
        result.record(Deep, "broad diff", &paths);
    } else if changes.len() > 1 || lines > 50 {
        result.record(Thorough, "multiple files or over 50 changed lines", &paths);
    }
    if minimum > Standard {
        result.record(minimum, "configured minimum", &[]);
    }
    result
}
