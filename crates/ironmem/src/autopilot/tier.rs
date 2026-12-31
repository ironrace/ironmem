//! Review depth only. Nothing here authorizes a merge.
use serde::{Deserialize, Serialize};

use super::review::RiskClass;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
/// Minimum review depth, ordered from least to most demanding.
pub enum Tier {
    Standard,
    Thorough,
    Deep,
}

/// Version covers fixed thresholds, path conventions and content rules, and
/// what earlier rounds add to a new one. Version 2 made reported risk and
/// unverified findings outlive the round they were reported in, so an
/// assessment that finished under version 1 has to be done again.
pub const POLICY_VERSION: u32 = 2;
pub(super) const THOROUGH_MAX_FILES: usize = 20;
const THOROUGH_MAX_LINES: usize = 500;
const THOROUGH_MAX_BYTES: usize = 256 * 1024;
const STANDARD_MAX_LINES: usize = 50;
const STANDARD_MAX_BYTES: usize = 8 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
/// One rule and the changed paths responsible for it.
pub struct Trigger {
    pub tier: Tier,
    pub rule: String,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
/// Monotone review depth with all contributing reasons.
pub struct Selection {
    tier: Tier,
    triggers: Vec<Trigger>,
}

impl Selection {
    /// Highest applicable review floor.
    pub fn tier(&self) -> Tier {
        self.tier
    }
    /// All observed rules, including reasons for earlier tiers.
    pub fn triggers(&self) -> &[Trigger] {
        &self.triggers
    }

    pub(super) fn record(&mut self, tier: Tier, rule: &str, paths: &[String]) {
        self.tier = self.tier.max(tier);
        self.triggers.push(Trigger {
            tier,
            rule: rule.into(),
            paths: paths.to_vec(),
        });
    }

    /// Retain preceding reasons even on escalation.
    pub fn reviewer_risk(&mut self, risk: RiskClass) {
        let floor = reviewer_risk_floor(risk);
        self.record(floor, &format!("reviewer: {risk:?}"), &[]);
    }
}

/// Minimum tier implied by a reviewer classification.
pub fn reviewer_risk_floor(risk: RiskClass) -> Tier {
    match risk {
        RiskClass::Security => Tier::Deep,
        RiskClass::DependencyBump
        | RiskClass::Logic
        | RiskClass::Protocol
        | RiskClass::PublicApi => Tier::Thorough,
        RiskClass::Documentation | RiskClass::MechanicalRename | RiskClass::TestOnly => {
            Tier::Standard
        }
    }
}

#[derive(Default, Debug)]
pub(super) struct Change {
    pub type_change: bool,
    pub sensitive_context: bool,
    pub paths: Vec<String>,
    pub unusual_mode: bool,
    pub gitlink: bool,
    pub binary: bool,
    pub exact_rename: bool,
    pub new_file: bool,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

pub(super) fn sensitive(value: &str) -> bool {
    // Keep authService and userAuth visible without matching "author".
    let plain = value.to_ascii_lowercase();
    let mut lower = String::with_capacity(value.len());
    let mut previous_lower = false;
    for ch in value.chars() {
        if previous_lower && ch.is_ascii_uppercase() {
            lower.push('_');
        }
        lower.push(ch.to_ascii_lowercase());
        previous_lower = ch.is_ascii_lowercase();
    }
    [
        "authentication",
        "authoriz",
        "authoris",
        "authentic",
        "authz",
        "authn",
        "refund",
        "subscription",
        "pricing",
        "price",
        "charge",
        "checkout",
        "schema.sql",
        "schema.prisma",
        "alembic/",
        "alter table",
        "create table",
        "drop table",
        "transaction",
        "spawn(",
        ".lock(",
        "async ",
        "channel(",
        "unsafe ",
        "chmod",
        "sudo ",
        "hmac",
        "signature",
        "crypto",
        "privilege",
        "codeowners",
        "admin",
        "role_",
        "roles/",
        "migrations/",
        "tokio::",
        "sso/",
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
        "access_token",
        "refresh_token",
        "bearer ",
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
        "thread::",
        "threading",
        "std::thread",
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
    .any(|word| plain.contains(word) || lower.contains(word))
        || lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|s| {
            matches!(
                s,
                "auth"
                    | "ssn"
                    | "thread"
                    | "token"
                    | "tokens"
                    | "roles"
                    | "threads"
                    | "role"
                    | "async"
                    | "channel"
                    | "spawn"
                    | "ddl"
                    | "jwt"
            )
        })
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
            | "composer.json"
            | "build.gradle"
            | "gemfile"
            | "setup.py"
            | "npm-shrinkwrap.json"
            | "cmakelists.txt"
            | "conftest.py"
            | "__init__.py"
    ) || (name.ends_with(".md")
        && (name.starts_with("agents.") || name.starts_with("claude.") || name.contains("prompt")))
        || (name.ends_with(".txt")
            && (name.starts_with("requirements") || name.starts_with("constraints")))
        || path.split('/').any(|p| {
            matches!(
                p,
                "prompts"
                    | "prompt"
                    | "commands"
                    | "agents"
                    | "skills"
                    | "fixtures"
                    | "snapshots"
                    | "__snapshots__"
                    | "goldens"
                    | "golden"
            )
        })
        || name.ends_with(".lock")
        || name.contains("lockfile")
        || name.contains("-lock.")
        || name.ends_with(".lockb")
        || path.starts_with('.')
        || path.contains("/.")
        || path.contains("instructions")
}

fn docs(p: &str) -> bool {
    p.ends_with(".md") || p.ends_with(".rst") || p.ends_with(".adoc")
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
    if changes.is_empty() || changes.iter().any(|c| c.paths.is_empty()) {
        result.record(Deep, "incomplete change evidence", &[]);
        return result;
    }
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
    let mut bytes = 0;
    for c in changes {
        let paths = &c.paths;
        lines += c.added.len() + c.removed.len();
        bytes += c
            .added
            .iter()
            .chain(&c.removed)
            .map(String::len)
            .sum::<usize>();
        let names: Vec<_> = paths.iter().map(|p| p.to_ascii_lowercase()).collect();
        if paths.iter().any(|p| sensitive(p)) {
            result.record(Deep, "sensitive path", paths);
        }
        if c.sensitive_context {
            result.record(Deep, "sensitive hunk context or moved content", paths);
        }
        if c.added.iter().chain(&c.removed).any(|line| sensitive(line)) {
            result.record(Deep, "sensitive changed lines", paths);
        }
        if c.binary {
            result.record(Deep, "binary or non-UTF-8 evidence", paths);
        }
        if c.unusual_mode {
            result.record(Thorough, "nonregular mode", paths);
        }
        if names.iter().any(|p| special(p)) {
            result.record(Thorough, "manifest or instructions", paths);
        } else if names.iter().all(|p| docs(p) && !test(p)) {
            result.record(Standard, "documentation", paths);
        } else if names.iter().all(|p| test(p)) {
            // Changes to existing tests can weaken assertions or disable discovery.
            let test_source = names.iter().all(|p| {
                let name = p.rsplit('/').next().unwrap_or(p);
                (p.split('/')
                    .any(|c| matches!(c, "tests" | "test" | "__tests__"))
                    && (name.ends_with(".rs")
                        || name.starts_with("test_") && name.ends_with(".py")))
                    || name.ends_with("_test.go")
                    || name.ends_with("_test.py")
                    || [".test.js", ".test.ts", ".spec.js", ".spec.ts"]
                        .iter()
                        .any(|suffix| name.ends_with(suffix))
            });
            let weakening = !test_source
                || !c.new_file
                || c.added.is_empty()
                || !c.removed.is_empty()
                || c.added.iter().any(|s| {
                    let line = s.to_ascii_lowercase();
                    [
                        "fit(",
                        "fdescribe(",
                        "xit(",
                        "xdescribe(",
                        ".only",
                        "pytest_collection",
                        "filterwarnings",
                        "skip",
                        "ignore",
                        "xfail",
                        "disabled",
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
        } else if c.exact_rename {
            // Git's R100 only proves byte equality. A new name can enable
            // execution, for example when a file becomes a Cargo build script.
            result.record(Thorough, "rename may change runtime behavior", paths);
        } else {
            result.record(Thorough, "runtime or ambiguous", paths);
        }
    }
    let paths: Vec<_> = changes
        .iter()
        .flat_map(|c| c.paths.iter().cloned())
        .collect();
    if changes.len() > THOROUGH_MAX_FILES
        || lines > THOROUGH_MAX_LINES
        || bytes > THOROUGH_MAX_BYTES
    {
        result.record(Deep, "broad diff", &paths);
    } else if changes.len() > 1 || lines > STANDARD_MAX_LINES || bytes > STANDARD_MAX_BYTES {
        result.record(Thorough, "over Standard size limit", &paths);
    }
    if minimum > Standard {
        result.record(minimum, "configured minimum", &[]);
    }
    result
}
