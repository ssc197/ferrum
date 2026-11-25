//! Claude Code's `AskUserQuestion` tool: parsing its questions and building the answer.
//!
//! The tool's input (what the model sends):
//! `{"questions":[{"question","header","multiSelect","options":[{"label","description"}]}]}`.
//! A host answers by allowing the call with the input plus `"answers"`: an object keyed by
//! the question's text whose value is the chosen label (a multi-select: the labels joined
//! with `", "`), or the user's own text for "Other". The Agent SDK types fix only the
//! `annotations[question].unanswered` side of this (`'skipped' | 'replied_in_chat' |
//! 'dismissed'`, behind the `ask_user_question_unanswered_v1` capability); the input and
//! `answers` shapes are taken from Claude Code's behaviour and changelog (see
//! A declined question is a deny, which needs no capability.

use serde_json::Value;

use super::tools::{cap, one_line, strip_ansi};

pub const MAX_QUESTIONS: usize = 4;
pub const MAX_OPTIONS: usize = 12;
const MAX_QUESTION: usize = 1000;
const MAX_HEADER: usize = 80;
const MAX_LABEL: usize = 200;
const MAX_DESCRIPTION: usize = 600;
/// The longest free-text answer accepted from the client.
pub const MAX_OTHER: usize = 2000;

/// The ACP-level request method (an extension method: ACP custom methods start with `_`).
pub const METHOD: &str = "_ferrum/ask_questions";

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub question: String,
    pub header: String,
    pub multi: bool,
    /// `(label, description)`.
    pub options: Vec<(String, String)>,
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Ok(Vec<Question>),
    /// Not the documented shape: the tool is treated as one Ferrum cannot present.
    Unparseable,
    /// The documented shape, over a bound: refused with the reason.
    TooLarge(String),
}

pub fn parse(input: &Value) -> Parsed {
    if input.get("answers").is_some() {
        // already answered by the model: never forwarded as if the user had chosen
        return Parsed::Unparseable;
    }
    let Some(qs) = input.get("questions").and_then(Value::as_array).filter(|q| !q.is_empty()) else { return Parsed::Unparseable };
    if qs.len() > MAX_QUESTIONS {
        return Parsed::TooLarge(format!("it asks {} questions, more than the {MAX_QUESTIONS} Ferrum shows", qs.len()));
    }
    let mut out: Vec<Question> = Vec::new();
    for q in qs {
        let Some(text) = q.get("question").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) else { return Parsed::Unparseable };
        let header = match q.get("header") {
            None | Some(Value::Null) => "",
            Some(Value::String(h)) => h.as_str(),
            Some(_) => return Parsed::Unparseable,
        };
        let multi = match q.get("multiSelect") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Parsed::Unparseable,
        };
        let Some(opts) = q.get("options").and_then(Value::as_array).filter(|o| !o.is_empty()) else { return Parsed::Unparseable };
        if opts.len() > MAX_OPTIONS {
            return Parsed::TooLarge(format!("a question has {} options, more than the {MAX_OPTIONS} Ferrum shows", opts.len()));
        }
        if text.len() > MAX_QUESTION || header.len() > MAX_HEADER {
            return Parsed::TooLarge("a question or header is longer than Ferrum shows in full".into());
        }
        let mut options: Vec<(String, String)> = Vec::new();
        for o in opts {
            let Some(label) = o.get("label").and_then(Value::as_str).filter(|l| !l.trim().is_empty()) else { return Parsed::Unparseable };
            let desc = match o.get("description") {
                None | Some(Value::Null) => "",
                Some(Value::String(d)) => d.as_str(),
                Some(_) => return Parsed::Unparseable,
            };
            if label.len() > MAX_LABEL || desc.len() > MAX_DESCRIPTION {
                return Parsed::TooLarge("an option is longer than Ferrum shows in full".into());
            }
            // two options with one label cannot be told apart in the answer
            if options.iter().any(|(l, _)| l == label) {
                return Parsed::Unparseable;
            }
            options.push((label.to_string(), desc.to_string()));
        }
        // the answers are keyed by the question's text
        if out.iter().any(|p| p.question == text) {
            return Parsed::Unparseable;
        }
        out.push(Question { question: text.to_string(), header: header.to_string(), multi, options });
    }
    Parsed::Ok(out)
}

/// The text shown for a model-supplied string: control characters and escapes removed.
pub fn clean(s: &str, n: usize) -> String {
    cap(&strip_ansi(s), n)
}

/// The ACP request's `questions` (display text only; the answer refers to labels).
pub fn to_client(qs: &[Question]) -> Value {
    Value::Array(
        qs.iter()
            .map(|q| {
                serde_json::json!({
                    "question": clean(&q.question, MAX_QUESTION),
                    "header": one_line(&q.header, MAX_HEADER),
                    "multiSelect": q.multi,
                    "options": q.options.iter().map(|(l, d)| serde_json::json!({ "label": one_line(l, MAX_LABEL), "description": clean(d, MAX_DESCRIPTION) })).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

/// One question's selections from the client: the labels chosen (as shown) and the
/// user's own text.
#[derive(Debug, PartialEq)]
pub struct Selection {
    pub selected: Vec<String>,
    pub other: Option<String>,
}

/// The client's answer, checked against the questions asked: `None` unless every
/// question has an answer that its options (or its own text) can explain.
pub fn answers_from_client(qs: &[Question], result: &Value) -> Option<Vec<Selection>> {
    let outcome = result.get("outcome")?;
    if outcome.get("outcome").and_then(Value::as_str) != Some("answered") {
        return None;
    }
    let arr = outcome.get("answers")?.as_array()?;
    if arr.len() != qs.len() {
        return None;
    }
    let mut out = Vec::new();
    for (q, a) in qs.iter().zip(arr) {
        let mut selected: Vec<String> = Vec::new();
        for s in a.get("selected").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            let label = s.as_str()?;
            // the label as the client showed it, mapped back to the real one
            let real = q.options.iter().map(|(l, _)| l).find(|l| one_line(l, MAX_LABEL) == label)?;
            if selected.contains(real) {
                return None;
            }
            selected.push(real.clone());
        }
        let other = match a.get("other") {
            None | Some(Value::Null) => None,
            Some(Value::String(t)) => {
                let t = t.trim();
                if t.is_empty() {
                    None
                } else if t.len() > MAX_OTHER {
                    return None;
                } else {
                    Some(t.to_string())
                }
            }
            Some(_) => return None,
        };
        let n = selected.len() + usize::from(other.is_some());
        if n == 0 || (!q.multi && n != 1) {
            return None;
        }
        // keep the options' order (the join is the same however they were ticked)
        selected.sort_by_key(|l| q.options.iter().position(|(o, _)| o == l));
        out.push(Selection { selected, other });
    }
    Some(out)
}

/// The tool input with `answers` added: the original text byte for byte, one member more.
pub fn answered_input(input_raw: &str, qs: &[Question], sel: &[Selection]) -> Option<String> {
    let body = input_raw.trim_end().strip_suffix('}')?;
    let mut answers = serde_json::Map::new();
    for (q, s) in qs.iter().zip(sel) {
        let mut parts: Vec<&str> = s.selected.iter().map(String::as_str).collect();
        if let Some(o) = &s.other {
            parts.push(o);
        }
        answers.insert(q.question.clone(), Value::String(parts.join(", ")));
    }
    let sep = if body.trim_end().ends_with('{') { "" } else { "," };
    Some(format!("{body}{sep}\"answers\":{}}}", Value::Object(answers)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input() -> Value {
        json!({"questions":[
            {"question":"Which library?","header":"Library","multiSelect":false,"options":[{"label":"A","description":"a"},{"label":"B","description":"b"}]},
            {"question":"Which checks?","header":"Checks","multiSelect":true,"options":[{"label":"lint","description":""},{"label":"test","description":""},{"label":"fmt","description":""}]}
        ]})
    }

    #[test]
    fn parses_the_documented_shape_and_refuses_the_rest() {
        let Parsed::Ok(q) = parse(&input()) else { panic!() };
        assert_eq!(q.len(), 2);
        assert!(q[1].multi && q[1].options.len() == 3);
        assert_eq!(parse(&json!({})), Parsed::Unparseable);
        assert_eq!(parse(&json!({"questions":[]})), Parsed::Unparseable);
        assert_eq!(parse(&json!({"questions":[{"question":"q","options":[]}]})), Parsed::Unparseable);
        let mut with_answers = input();
        with_answers["answers"] = json!({"Which library?":"A"});
        assert_eq!(parse(&with_answers), Parsed::Unparseable);
        let many = json!({"questions": (0..5).map(|i| json!({"question":format!("q{i}"),"options":[{"label":"x"}]})).collect::<Vec<_>>()});
        assert!(matches!(parse(&many), Parsed::TooLarge(_)));
        let dup = json!({"questions":[{"question":"q","options":[{"label":"x"},{"label":"x"}]}]});
        assert_eq!(parse(&dup), Parsed::Unparseable);
    }

    #[test]
    fn the_answer_must_be_explained_by_the_options() {
        let Parsed::Ok(q) = parse(&input()) else { panic!() };
        let good = json!({"outcome":{"outcome":"answered","answers":[{"selected":["A"]},{"selected":["test","lint"],"other":"docs"}]}});
        let s = answers_from_client(&q, &good).unwrap();
        assert_eq!(s[1].selected, vec!["lint", "test"]);
        for bad in [
            json!({"outcome":{"outcome":"answered","answers":[{"selected":["A"]}]}}),
            json!({"outcome":{"outcome":"answered","answers":[{"selected":["Z"]},{"selected":["lint"]}]}}),
            json!({"outcome":{"outcome":"answered","answers":[{"selected":["A","B"]},{"selected":["lint"]}]}}),
            json!({"outcome":{"outcome":"answered","answers":[{"selected":[]},{"selected":["lint"]}]}}),
            json!({"outcome":{"outcome":"declined"}}),
            json!({"outcome":{"outcome":"cancelled"}}),
            json!({}),
        ] {
            assert!(answers_from_client(&q, &bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_answer_line_keeps_the_input_and_adds_answers() {
        let Parsed::Ok(q) = parse(&input()) else { panic!() };
        let good = json!({"outcome":{"outcome":"answered","answers":[{"selected":["B"]},{"selected":["lint","fmt"],"other":"docs"}]}});
        let s = answers_from_client(&q, &good).unwrap();
        let raw = r#"{ "questions" : [1] }"#;
        let out = answered_input(raw, &q, &s).unwrap();
        assert!(out.starts_with(r#"{ "questions" : [1] ,"answers":{"#), "{out}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["answers"]["Which library?"], "B");
        assert_eq!(v["answers"]["Which checks?"], "lint, fmt, docs");
    }
}
