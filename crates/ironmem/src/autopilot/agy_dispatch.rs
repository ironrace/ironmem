//! Antigravity CLI headless stream protocol. Measured with agy on 2026-12-28.
//! https://antigravity.google/docs/cli/headless/
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::autopilot::dispatch::{DispatchSpec, SessionMode};
use crate::autopilot::implementer::Implementer;
use crate::autopilot::invocation::{
    validation, FinalVerdict, InvocationArtifacts, ParsedRun, SpawnFile, SupervisedCli,
};
use crate::error::MemoryError;

pub struct AgyCli;

pub(super) fn gemini_slug(model: &str) -> bool {
    model.strip_prefix("gemini-").is_some_and(|suffix| {
        suffix.starts_with(|c: char| c.is_ascii_alphanumeric())
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
    })
}

fn conversation(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|uuid| !uuid.is_nil() && uuid.to_string() == id)
}

// The supervisor, not a shared language server, must own all work. Only
// the schema path, model and optional UUID vary. Keep ps matching in sync.
const PREFIX: [&str; 3] = ["--no-server", "--disable-slash-commands", "--model"];
const STREAM: [&str; 6] = [
    "--dangerously-skip-permissions",
    "--output-format",
    "stream-json",
    "--input-format",
    "stream-json",
    "--json-schema",
];

pub(super) fn marker<'a>(
    mut args: impl Iterator<Item = &'a str>,
) -> Result<Option<&'a str>, String> {
    // ProcessRow::marker ignores a refusal unless the argv carries an
    // actual Autopilot marker. Never adopt an unrelated prompt quoting one.
    let ambiguous = "unrecognized Agy invocation";
    if !args.by_ref().take(PREFIX.len()).eq(PREFIX)
        || !args.next().is_some_and(gemini_slug)
        || !args.by_ref().take(STREAM.len()).eq(STREAM)
    {
        return Err(ambiguous.into());
    }
    let schema = args.next().ok_or(ambiguous)?;
    match args.next() {
        None => Ok(Some(schema)),
        Some("--conversation")
            if args.next().is_some_and(conversation) && args.next().is_none() =>
        {
            Ok(Some(schema))
        }
        _ => Err(ambiguous.into()),
    }
}

fn prompt_path(a: &InvocationArtifacts) -> PathBuf {
    Path::new(&a.schema_path).with_file_name("prompt.jsonl")
}

impl SupervisedCli for AgyCli {
    fn implementer(&self) -> Implementer {
        Implementer::Agy
    }

    fn argv(
        &self,
        _repo: &Path,
        spec: &DispatchSpec,
        a: &InvocationArtifacts,
    ) -> Result<Vec<String>, MemoryError> {
        if !gemini_slug(&spec.model) {
            return Err(validation("Agy requires a gemini-* model slug"));
        }
        let mut args: Vec<_> = PREFIX
            .into_iter()
            .chain([spec.model.as_str()])
            .chain(STREAM)
            .chain([a.schema_path.as_str()])
            .map(str::to_owned)
            .collect();
        if let Some(id) = self.expected_native_id(spec) {
            if !conversation(&id) {
                return Err(validation("Agy resume requires a native conversation UUID"));
            }
            args.extend(["--conversation".into(), id]);
        }
        Ok(args)
    }

    fn spawn_files(&self, spec: &DispatchSpec, a: &InvocationArtifacts) -> Vec<SpawnFile> {
        let user = serde_json::json!({"event":"user","message":{"content":spec.condition}});
        vec![SpawnFile {
            path: prompt_path(a),
            contents: format!("{user}\n").into_bytes(),
        }]
    }

    fn stdin_file(&self, a: &InvocationArtifacts) -> Option<PathBuf> {
        Some(prompt_path(a))
    }

    fn expected_native_id(&self, spec: &DispatchSpec) -> Option<String> {
        match &spec.session {
            SessionMode::New { .. } => None,
            SessionMode::Resume { session_uuid } => Some(session_uuid.clone()),
        }
    }

    fn parse(
        &self,
        journal: &str,
        _final_text: Result<String, MemoryError>,
        _expected_native_id: Option<&str>,
    ) -> ParsedRun {
        parse_stream(journal)
    }
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Init { conversation_id: String, init: Init },
    StepUpdate { step_update: Step },
    Result { result: Terminal },
}

#[derive(Deserialize)]
struct Init {
    model: String,
}
#[derive(Deserialize)]
struct Step {
    conversation_id: String,
}
#[derive(Deserialize)]
struct Terminal {
    conversation_id: String,
    status: String,
    num_turns: u64,
    structured_output: Option<FinalVerdict>,
    finished_reason: Option<String>,
}

// Never parse text_delta or response. Agy can concatenate prose and
// repeated answers in response even on success. The parsed object belongs
// to one final result. A partial timeout can carry SUCCESS *and* that object.
fn parse_stream(journal: &str) -> ParsedRun {
    let mut events = journal
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str::<Event>);
    let Some(Ok(Event::Init {
        conversation_id: id,
        init,
    })) = events.next()
    else {
        return ParsedRun::failed(
            vec!["missing or invalid Agy init".into()],
            None,
            0,
            !journal.is_empty(),
        );
    };
    if !conversation(&id) || !gemini_slug(&init.model) {
        return ParsedRun::failed(
            vec!["invalid Agy conversation or model".into()],
            None,
            0,
            true,
        );
    }
    let mut native = Some(id.clone());
    let mut verdict = None;
    let mut error = None;
    let mut turns = 0;
    for event in events {
        match event {
            Ok(Event::Init { .. }) => {
                native = None;
                error = Some("duplicate Agy init");
                break;
            }
            Ok(Event::StepUpdate {
                step_update: Step { conversation_id },
            })
            | Ok(Event::Result {
                result: Terminal {
                    conversation_id, ..
                },
            }) if conversation_id != id => {
                native = None;
                error = Some("conflicting Agy conversation IDs");
                break;
            }
            _ if turns != 0 => {
                error = Some("unexpected event after Agy result");
                break;
            }
            Ok(Event::StepUpdate { .. }) => {}
            Ok(Event::Result { result }) => {
                // num_turns is cumulative, including prior prompts and
                // schema retries. This invocation supplied one user turn.
                turns = 1;
                if result.status != "SUCCESS"
                    || result.num_turns == 0
                    || result.finished_reason.is_some()
                {
                    error = Some("failed or partial Agy result");
                    break;
                }
                verdict = result.structured_output;
            }
            Err(_) => {
                error = Some("malformed Agy journal event");
                break;
            }
        }
    }
    let mut parsed = ParsedRun::from_evidence(
        "Agy",
        error.into_iter().map(String::from).collect(),
        native,
        verdict,
        turns,
        true,
    );
    parsed.observed_model = Some(init.model);
    parsed
}

#[cfg(test)]
mod tests {
    use crate::autopilot::agy_dispatch::{marker, parse_stream};
    use crate::autopilot::dispatch::Verdict;
    const INIT: &str = r#"{"event":"init","conversation_id":"11111111-2222-3333-4444-555555555555","init":{"model":"gemini-4-neon-low"}}"#;
    const STEP: &str = r#"{"event":"step_update","step_update":{"conversation_id":"11111111-2222-3333-4444-555555555555","step_type":"finish","state":"DONE"}}"#;
    const RESULT: &str = r#"{"event":"result","result":{"conversation_id":"11111111-2222-3333-4444-555555555555","status":"SUCCESS","num_turns":4,"response":"untrusted","structured_output":{"verdict":"met","reason":"ok"}}}"#;

    #[test]
    fn only_one_successful_structured_result_is_authoritative() {
        let journal = format!("{INIT}\n{STEP}\n{RESULT}\n");
        let parsed = parse_stream(&journal);
        assert_eq!(parsed.verdict().unwrap().verdict, Verdict::Met);
        assert_eq!(parsed.turns(), 1);
        for bad in [
            format!("{INIT}\n{STEP}"),
            RESULT.to_owned(),
            format!("{journal}{STEP}"),
            format!("{journal}{RESULT}"),
            format!("{INIT}\n{journal}"),
            format!("{INIT}\nunknown\n{RESULT}"),
            format!("{INIT}\n{}\n{RESULT}", STEP.replace("1111", "7777")),
            journal.replace("SUCCESS", "FAILED"),
            journal.replace("structured_output", "other"),
            journal.replace("\"met\"", "\"unknown\""),
            journal.replace("\"ok\"", "\"ok\",\"extra\":true"),
            journal.replace("\"num_turns\":4", "\"num_turns\":0"),
            journal.replace(
                "\"num_turns\":4",
                "\"num_turns\":4,\"finished_reason\":\"print_timeout\"",
            ),
        ] {
            assert!(parse_stream(&bad).verdict().is_none(), "{bad}");
        }
    }

    #[test]
    fn resume_marker_is_unambiguous() {
        let argv="--no-server --disable-slash-commands --model gemini-test --dangerously-skip-permissions --output-format stream-json --input-format stream-json --json-schema /schema.json --conversation 11111111-2222-3333-4444-555555555555";
        assert_eq!(marker(argv.split_whitespace()), Ok(Some("/schema.json")));
        for bad in [
            format!("{argv} --json-schema /other"),
            format!("--print {argv}"),
            argv.replace("1111", "oops"),
        ] {
            assert!(marker(bad.split_whitespace()).is_err());
        }
    }
}
