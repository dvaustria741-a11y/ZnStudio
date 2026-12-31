//! Roblox Experience Maturity & Compliance Questionnaire client + auto-filler.
//!
//! Talks directly to `apis.roblox.com/experience-questionnaire` using the same
//! V1 (legacy) and V2 (IARC + Roblox Additional Questions) flows as Creator
//! Hub's `/dashboard/creations/experiences/{id}/content-rating`:
//! - `GET  /v1/questionnaires/{universeId}/latest`
//! - `GET  /v1/questionnaires/{questionnaireId}?localeCode=en_us`
//! - V1 (`isLegacyQuestionnaire == true`):
//!   - `POST /v1/responses/{universeId}/submissions`
//! - V2 (`isLegacyQuestionnaire == false`, default):
//!   - `POST /v2/responses/{universeId}/submissions` (main IARC questionnaire)
//!   - `GET  /v2/questionnaires/additional/universes/{universeId}?localeCode=en_us`
//!   - `POST /v2/responses/{universeId}/submissions` (additional Roblox questionnaire, if present)
//!   - `POST /v2/responses/preview?localeCode=en_us` (best-effort rating preview & eligibility check)
//!   - `POST /v2/responses/publish`
//!   - `GET  /v1/responses/{universeId}/submissions/statuses` (publish status check)

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cloud::{error_message, json as parse_json, CloudApi};
use crate::game_settings::AgeGuidelines;
use crate::{Error, Result};

/// Exact Content-Type header sent by Creator Hub's `experience-questionnaire` client.
const JSON_PATCH_CONTENT_TYPE: &str = "application/json-patch+json";

/// Disabled option IDs hardcoded in Creator Hub's questionnaire UI (`bt`).
const DISABLED_OPTION_IDS: [&str; 2] = [
    "cee6d2e0-8b28-6bc3-a803-cad77d80037d",
    "ee2239df-dee1-895e-7b6a-d7e0a66e2e46",
];

/// A single submitted answer in `response.answers`.
///
/// Matches Roblox's schema: `value` is a JSON-encoded string — `"\"<option_id>\""`
/// for `RadioButtonQuestion` and `"[\"<option_id>\"]"` for `CheckBoxQuestion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionnaireAnswer {
    pub question_id: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Questionnaire {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub sections: Vec<QuestionnaireSection>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionnaireSection {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub questions: Vec<QuestionnaireQuestion>,
    #[serde(default)]
    pub metadata: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionnaireQuestion {
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub options: Vec<QuestionnaireOption>,
    #[serde(default)]
    pub metadata: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionnaireOption {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub metadata: HashMap<String, String>,
    #[serde(default)]
    pub child_questions: Vec<QuestionnaireQuestion>,
    #[serde(default)]
    pub child_sections: Vec<QuestionnaireSection>,
}

/// Summary returned after auto-filling and publishing an experience's questionnaires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoFillQuestionnaireResult {
    /// Number of questionnaires submitted (1 for V1 or V2-only, 2 for V2 main + additional).
    pub questionnaires_submitted: usize,
    /// Total number of questions answered across all submitted questionnaires.
    pub questions_answered: usize,
    /// Resulting content maturity rating (from `multi-age-recommendation` or V2 preview).
    pub guidelines: Option<AgeGuidelines>,
    /// True if Roblox accepted the publish request and assignment is still pending.
    pub publish_pending: bool,
}

impl AutoFillQuestionnaireResult {
    pub fn summary_text(&self) -> String {
        let q_word = if self.questionnaires_submitted == 1 {
            "questionnaire"
        } else {
            "questionnaires"
        };
        let a_word = if self.questions_answered == 1 {
            "answer"
        } else {
            "answers"
        };
        let rating = self
            .guidelines
            .as_ref()
            .map(|g| {
                if !g.display_name.is_empty() {
                    g.display_name.as_str()
                } else {
                    g.content_maturity.as_str()
                }
            })
            .filter(|s| !is_unrated_label(s));
        match (rating, self.publish_pending) {
            (Some(r), false) => format!(
                "Submitted {} {q_word} ({} {a_word}) — Content Maturity: {r}.",
                self.questionnaires_submitted, self.questions_answered
            ),
            (Some(r), true) => format!(
                "Submitted {} {q_word} ({} {a_word}) — expected rating: {r} (assignment pending).",
                self.questionnaires_submitted, self.questions_answered
            ),
            (None, true) => format!(
                "Submitted {} {q_word} ({} {a_word}) — Roblox is finalizing the rating.",
                self.questionnaires_submitted, self.questions_answered
            ),
            (None, false) => format!(
                "Submitted {} {q_word} ({} {a_word}).",
                self.questionnaires_submitted, self.questions_answered
            ),
        }
    }
}

pub fn is_unrated_label(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "" | "unknown" | "unrated" | "na" | "n/a"
    )
}

fn is_usable_option(opt: &QuestionnaireOption) -> bool {
    if opt.id.is_empty() || DISABLED_OPTION_IDS.contains(&opt.id.as_str()) {
        return false;
    }
    !opt.metadata
        .get("ViolativeOption")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

fn option_explicitly_no_descriptor(opt: &QuestionnaireOption) -> bool {
    opt.metadata.contains_key("content-descriptor")
        && opt
            .metadata
            .get("content-descriptor-contains")
            .is_some_and(|v| v.eq_ignore_ascii_case("false"))
}

fn option_contains_descriptor(opt: &QuestionnaireOption) -> bool {
    if opt
        .metadata
        .get("content-descriptor-contains")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    let question_forces_descriptor = |q: &QuestionnaireQuestion| {
        let usable: Vec<&QuestionnaireOption> =
            q.options.iter().filter(|o| is_usable_option(o)).collect();
        !usable.is_empty() && usable.iter().all(|o| option_contains_descriptor(o))
    };
    opt.child_questions.iter().any(question_forces_descriptor)
        || opt
            .child_sections
            .iter()
            .any(|s| s.questions.iter().any(question_forces_descriptor))
}

fn option_is_compliant(opt: &QuestionnaireOption) -> bool {
    if opt
        .metadata
        .get("compliance-api-respected")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    if let Some(label) = opt.metadata.get("content-descriptor-label") {
        let lower = label.to_ascii_lowercase().replace('_', "");
        if lower.contains("regionalcompliance") && lower.contains("policyapifollowed") {
            return true;
        }
    }
    if let Some(dim) = opt.metadata.get("content-descriptor-dimension") {
        if let Ok(v) = serde_json::from_str::<Value>(dim) {
            let name = v
                .get("dimensionName")
                .and_then(Value::as_str)
                .unwrap_or("");
            let val = v
                .get("dimensionValue")
                .and_then(Value::as_str)
                .unwrap_or("");
            if name.eq_ignore_ascii_case("regionalcompliance")
                && val.eq_ignore_ascii_case("policyapifollowed")
            {
                return true;
            }
        }
    }
    opt.child_questions
        .iter()
        .any(|q| q.options.iter().any(option_is_compliant))
        || opt.child_sections.iter().any(|s| {
            s.questions
                .iter()
                .any(|q| q.options.iter().any(option_is_compliant))
        })
}

fn is_game_app_type_text(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    if lower.contains("non-game") || lower.contains("nongame") || lower.contains("not a game") {
        return false;
    }
    lower == "game"
        || lower == "games"
        || lower == "video game"
        || lower == "video games"
        || lower.starts_with("game ")
        || lower.starts_with("game,")
        || lower.starts_with("game:")
        || lower.starts_with("game -")
        || lower.starts_with("game/")
        || lower.starts_with("games ")
        || lower.starts_with("games,")
}

/// Scores how strongly an option's text represents a clean "No" / "None" answer.
/// Returns `0` if not negative, higher values for stronger matches.
fn negative_text_score(text: &str) -> u8 {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return 0;
    }
    if matches!(
        lower.as_str(),
        "no" | "none" | "none of the above" | "none of these" | "n/a" | "not applicable" | "never"
    ) {
        return 4;
    }
    if lower.starts_with("no,")
        || lower.starts_with("no ")
        || lower.starts_with("no.")
        || lower.starts_with("no —")
        || lower.starts_with("no -")
        || lower.starts_with("none ")
        || lower.starts_with("none,")
        || lower.starts_with("none.")
    {
        return 3;
    }
    if lower.contains("does not contain")
        || lower.contains("do not contain")
        || lower.contains("does not include")
        || lower.contains("do not include")
        || lower.contains("does not feature")
        || lower.contains("does not have")
        || lower.contains("not present")
        || lower.contains("none of the above")
        || lower.contains("none of these")
        || lower.contains("never")
    {
        return 2;
    }
    if lower.starts_with("does not ") || lower.starts_with("do not ") || lower.starts_with("not ") {
        return 1;
    }
    0
}

fn option_has_children(opt: &QuestionnaireOption) -> bool {
    !opt.child_questions.is_empty() || !opt.child_sections.is_empty()
}

fn pick_radio_option<'a>(question: &'a QuestionnaireQuestion) -> Result<&'a QuestionnaireOption> {
    let usable: Vec<&QuestionnaireOption> = question
        .options
        .iter()
        .filter(|o| is_usable_option(o))
        .collect();
    let pool: Vec<&QuestionnaireOption> = if usable.is_empty() {
        question
            .options
            .iter()
            .filter(|o| !o.id.is_empty())
            .collect()
    } else {
        usable
    };
    if pool.is_empty() {
        return Err(Error::new(format!(
            "Questionnaire question '{}' ({}) has no selectable options.",
            question.text, question.id
        )));
    }

    // 1. Explicit Roblox metadata indicating "does not contain content descriptor" (`dX`).
    if let Some(&opt) = pool.iter().find(|o| option_explicitly_no_descriptor(o)) {
        return Ok(opt);
    }

    // 2. App-type / category step (options expand into `childSections`, no direct descriptor metadata).
    let has_child_sections = pool.iter().any(|o| !o.child_sections.is_empty());
    let has_descriptor_meta = question.options.iter().any(|o| {
        o.metadata.contains_key("content-descriptor")
            || o.metadata.contains_key("content-descriptor-contains")
    });
    if has_child_sections && !has_descriptor_meta {
        if let Some(&opt) = pool
            .iter()
            .find(|o| is_game_app_type_text(&o.text) && !o.child_sections.is_empty())
            .or_else(|| pool.iter().find(|o| is_game_app_type_text(&o.text)))
        {
            return Ok(opt);
        }
    }

    // 3. Narrow to options that do not force a content descriptor (`d_`).
    let non_desc: Vec<&QuestionnaireOption> = pool
        .iter()
        .copied()
        .filter(|o| !option_contains_descriptor(o))
        .collect();
    if non_desc.len() == 1 {
        return Ok(non_desc[0]);
    }
    let candidates = if !non_desc.is_empty() { non_desc } else { pool };

    // 4. Cleanest negative text ("No" / "None" / "None of the above"), preferring leaf options.
    if let Some(&opt) = candidates
        .iter()
        .filter(|o| negative_text_score(&o.text) > 0)
        .max_by_key(|o| (negative_text_score(&o.text), u8::from(!option_has_children(o))))
    {
        return Ok(opt);
    }

    // 5. Compliance question (prefer `compliance-api-respected` / `policyapifollowed`).
    if let Some(&opt) = candidates.iter().find(|o| option_is_compliant(o)) {
        return Ok(opt);
    }

    // 6. If exactly one option is a leaf (no child questions/sections), pick it (typical Yes/No branch).
    let leaves: Vec<&QuestionnaireOption> = candidates
        .iter()
        .copied()
        .filter(|o| !option_has_children(o))
        .collect();
    if leaves.len() == 1 {
        return Ok(leaves[0]);
    }

    // 7. Fallback: first usable option (or first option with childSections on an app-type step).
    if has_child_sections {
        if let Some(&opt) = candidates.iter().find(|o| !o.child_sections.is_empty()) {
            return Ok(opt);
        }
    }
    Ok(candidates[0])
}

fn pick_checkbox_option<'a>(question: &'a QuestionnaireQuestion) -> Result<&'a QuestionnaireOption> {
    let usable: Vec<&QuestionnaireOption> = question
        .options
        .iter()
        .filter(|o| is_usable_option(o))
        .collect();
    let pool: Vec<&QuestionnaireOption> = if usable.is_empty() {
        question
            .options
            .iter()
            .filter(|o| !o.id.is_empty())
            .collect()
    } else {
        usable
    };
    if pool.is_empty() {
        return Err(Error::new(format!(
            "Checkbox question '{}' ({}) has no selectable options.",
            question.text, question.id
        )));
    }
    if let Some(&opt) = pool.iter().find(|o| option_explicitly_no_descriptor(o)) {
        return Ok(opt);
    }
    if let Some(&opt) = pool
        .iter()
        .filter(|o| negative_text_score(&o.text) > 0)
        .max_by_key(|o| (negative_text_score(&o.text), u8::from(!option_has_children(o))))
    {
        return Ok(opt);
    }
    if let Some(&opt) = pool.iter().find(|o| !option_contains_descriptor(o)) {
        return Ok(opt);
    }
    Ok(pool[0])
}

fn fill_question(
    question: &QuestionnaireQuestion,
    out: &mut Vec<QuestionnaireAnswer>,
    seen: &mut HashSet<String>,
) -> Result<()> {
    if question.id.is_empty() || !seen.insert(question.id.clone()) {
        return Ok(());
    }
    match question.kind.as_str() {
        "RadioButtonQuestion" => {
            let opt = pick_radio_option(question)?;
            let value = serde_json::to_string(&opt.id)?;
            out.push(QuestionnaireAnswer {
                question_id: question.id.clone(),
                value,
            });
            for child_q in &opt.child_questions {
                fill_question(child_q, out, seen)?;
            }
            for child_s in &opt.child_sections {
                fill_section(child_s, out, seen)?;
            }
        }
        "CheckBoxQuestion" => {
            let opt = pick_checkbox_option(question)?;
            let value = serde_json::to_string(&vec![&opt.id])?;
            out.push(QuestionnaireAnswer {
                question_id: question.id.clone(),
                value,
            });
            for child_q in &opt.child_questions {
                fill_question(child_q, out, seen)?;
            }
            for child_s in &opt.child_sections {
                fill_section(child_s, out, seen)?;
            }
        }
        "TextBoxQuestion" => {
            return Err(Error::new(format!(
                "Unsupported TextBoxQuestion '{}' ({}) in Roblox questionnaire.",
                question.text, question.id
            )));
        }
        other => {
            if !question.options.is_empty() {
                let opt = pick_radio_option(question)?;
                let value = serde_json::to_string(&opt.id)?;
                out.push(QuestionnaireAnswer {
                    question_id: question.id.clone(),
                    value,
                });
                for child_q in &opt.child_questions {
                    fill_question(child_q, out, seen)?;
                }
                for child_s in &opt.child_sections {
                    fill_section(child_s, out, seen)?;
                }
            } else {
                return Err(Error::new(format!(
                    "Unsupported question type '{other}' ({}) in Roblox questionnaire.",
                    question.id
                )));
            }
        }
    }
    Ok(())
}

fn fill_section(
    section: &QuestionnaireSection,
    out: &mut Vec<QuestionnaireAnswer>,
    seen: &mut HashSet<String>,
) -> Result<()> {
    for q in &section.questions {
        fill_question(q, out, seen)?;
    }
    Ok(())
}

/// Automatically selects clean Minimal / All-Ages answers for every required
/// question in a Roblox Experience Questionnaire (including nested `childSections`
/// and `childQuestions` unlocked by the chosen options).
pub fn auto_fill_questionnaire(questionnaire: &Questionnaire) -> Result<Vec<QuestionnaireAnswer>> {
    let mut answers = Vec::new();
    let mut seen = HashSet::new();
    for section in &questionnaire.sections {
        fill_section(section, &mut answers, &mut seen)?;
    }
    if answers.is_empty() {
        return Err(Error::new(format!(
            "Questionnaire '{}' had no answerable questions.",
            questionnaire.id
        )));
    }
    Ok(answers)
}

fn parse_questionnaire_envelope(v: &Value) -> Result<Questionnaire> {
    let raw = v.get("questionnaire").unwrap_or(v);
    let q: Questionnaire = serde_json::from_value(raw.clone())
        .map_err(|e| Error::new(format!("Invalid questionnaire JSON from Roblox: {e}")))?;
    if q.id.is_empty() {
        return Err(Error::new("Roblox returned a questionnaire without an id."));
    }
    Ok(q)
}

fn find_question_text<'a>(sections: &'a [QuestionnaireSection], id: &str) -> Option<&'a str> {
    for s in sections {
        for q in &s.questions {
            if q.id == id {
                return Some(q.text.as_str());
            }
            for opt in &q.options {
                if let Some(found) = find_question_text_in_list(&opt.child_questions, id) {
                    return Some(found);
                }
                if let Some(found) = find_question_text(&opt.child_sections, id) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn find_question_text_in_list<'a>(
    questions: &'a [QuestionnaireQuestion],
    id: &str,
) -> Option<&'a str> {
    for q in questions {
        if q.id == id {
            return Some(q.text.as_str());
        }
        for opt in &q.options {
            if let Some(found) = find_question_text_in_list(&opt.child_questions, id) {
                return Some(found);
            }
            if let Some(found) = find_question_text(&opt.child_sections, id) {
                return Some(found);
            }
        }
    }
    None
}

fn check_v2_submission_response(
    status: u16,
    text: &str,
    questionnaire: &Questionnaire,
    label: &str,
) -> Result<()> {
    if !(200..300).contains(&status) {
        let why = error_message(text)
            .map(|m| format!(": {m}"))
            .unwrap_or_default();
        return Err(Error::new(format!(
            "Submit {label} questionnaire returned HTTP {status}{why}"
        )));
    }
    if let Some(v) = parse_json(text) {
        if v.get("isValid").and_then(Value::as_bool) == Some(false) {
            let details: Vec<String> = v
                .get("failures")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|f| {
                            let qid = f
                                .get("questionId")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown");
                            let qtxt = find_question_text(&questionnaire.sections, qid)
                                .map(|t| format!(" ({t})"))
                                .unwrap_or_default();
                            let reasons = f
                                .get("reasons")
                                .and_then(Value::as_array)
                                .map(|rs| {
                                    rs.iter()
                                        .filter_map(Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                })
                                .unwrap_or_default();
                            if reasons.is_empty() {
                                format!("{qid}{qtxt}")
                            } else {
                                format!("{qid}{qtxt}: {reasons}")
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let detail_str = if details.is_empty() {
                String::new()
            } else {
                format!(": {}", details.join("; "))
            };
            return Err(Error::new(format!(
                "Roblox rejected {label} questionnaire validation{detail_str}"
            )));
        }
    }
    Ok(())
}

fn parse_preview_response(text: &str) -> Result<Option<AgeGuidelines>> {
    let Some(v) = parse_json(text) else {
        return Ok(None);
    };
    if v.get("disableSubmitButton").and_then(Value::as_bool) == Some(true) {
        if let Some(msg) = v
            .get("userErrorMessage")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Err(Error::new(format!(
                "Roblox blocked questionnaire publish: {msg}"
            )));
        }
    }
    let display = v
        .pointer("/ageRecommendationDetails/summary/ageRecommendation/displayName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if display.is_empty() {
        return Ok(None);
    }
    Ok(Some(AgeGuidelines {
        content_maturity: display.to_ascii_lowercase(),
        display_name: display,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PublishPollState {
    NoneYet,
    Pending,
    Assigned,
    Failed,
}

fn inspect_publish_statuses(
    v: &Value,
    existing_ids: &HashSet<i64>,
    additional_id: Option<&str>,
) -> (PublishPollState, Option<String>) {
    let Some(statuses) = v.get("statuses").and_then(Value::as_array) else {
        return (PublishPollState::NoneYet, None);
    };
    let new_rows: Vec<&Value> = statuses
        .iter()
        .filter(|row| {
            row.get("id")
                .and_then(Value::as_i64)
                .map(|id| !existing_ids.contains(&id))
                .unwrap_or(true)
        })
        .collect();
    let row = additional_id
        .and_then(|aid| {
            new_rows
                .iter()
                .copied()
                .find(|r| r.get("robloxQuestionnaireId").and_then(Value::as_str) == Some(aid))
        })
        .or_else(|| new_rows.first().copied());
    let Some(row) = row else {
        return (PublishPollState::NoneYet, None);
    };
    let state = row
        .get("externalState")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let err_msg = row
        .get("error")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    match state.as_str() {
        "failed" | "error" | "rejected" => (PublishPollState::Failed, err_msg),
        "assigned" => (PublishPollState::Assigned, None),
        "pending" => (PublishPollState::Pending, None),
        _ => (PublishPollState::NoneYet, None),
    }
}

fn collect_status_ids(v: &Value) -> HashSet<i64> {
    v.get("statuses")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|r| r.get("id").and_then(Value::as_i64))
                .collect()
        })
        .unwrap_or_default()
}

fn has_rated_guidelines(g: &Option<AgeGuidelines>) -> bool {
    g.as_ref().is_some_and(|g| {
        !is_unrated_label(&g.display_name) || !is_unrated_label(&g.content_maturity)
    })
}

// ------------------------------------------------------------------ Native (sync) client

#[cfg(not(target_arch = "wasm32"))]
impl CloudApi {
    /// Automatically fills, submits, and publishes all required Experience
    /// Maturity & Compliance questionnaires (both V1 legacy and V2 IARC + Roblox
    /// Additional Questions) with Minimal / All-Ages answers.
    pub fn auto_fill_experience_questionnaires(
        &self,
        universe_id: u64,
    ) -> Result<AutoFillQuestionnaireResult> {
        self.auto_fill_experience_questionnaires_with_delay(
            universe_id,
            std::time::Duration::from_millis(1000),
        )
    }

    pub(crate) fn auto_fill_experience_questionnaires_with_delay(
        &self,
        universe_id: u64,
        poll_delay: std::time::Duration,
    ) -> Result<AutoFillQuestionnaireResult> {
        if universe_id == 0 {
            return Err(Error::new("Universe ID must be positive."));
        }
        let base = format!("{}/experience-questionnaire", self.ep.apis);

        // 1. Discover latest questionnaire ID and V1 vs V2 mode.
        let latest = self.get_json(
            &format!("{base}/v1/questionnaires/{universe_id}/latest"),
            "latest experience questionnaire",
        )?;
        let main_id = latest
            .get("questionnaireId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::new("Roblox did not return a questionnaireId for this experience."))?
            .to_string();
        let is_legacy = latest
            .get("isLegacyQuestionnaire")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // 2. Fetch and auto-fill main questionnaire.
        let main_json = self.get_json(
            &format!("{base}/v1/questionnaires/{main_id}?localeCode=en_us"),
            "experience questionnaire",
        )?;
        let main_q = parse_questionnaire_envelope(&main_json)?;
        let main_answers = auto_fill_questionnaire(&main_q)?;

        // 3. Legacy V1 path.
        if is_legacy {
            let body = json!({
                "questionnaireId": main_id,
                "response": { "answers": main_answers },
            })
            .to_string();
            let (status, text) = self.session.post_csrf(
                &format!("{base}/v1/responses/{universe_id}/submissions"),
                JSON_PATCH_CONTENT_TYPE,
                body.as_bytes(),
            )?;
            if !(200..300).contains(&status) {
                let why = error_message(&text)
                    .map(|m| format!(": {m}"))
                    .unwrap_or_default();
                return Err(Error::new(format!(
                    "Submit maturity questionnaire returned HTTP {status}{why}"
                )));
            }
            let guidelines = self.fetch_age_guidelines(universe_id);
            return Ok(AutoFillQuestionnaireResult {
                questionnaires_submitted: 1,
                questions_answered: main_answers.len(),
                guidelines,
                publish_pending: false,
            });
        }

        // 4. Modern V2 path (Main IARC + Additional Roblox Questions + Publish).
        let main_body = json!({
            "questionnaireId": main_id,
            "response": { "answers": main_answers },
        })
        .to_string();
        let (status, text) = self.session.post_csrf(
            &format!("{base}/v2/responses/{universe_id}/submissions"),
            JSON_PATCH_CONTENT_TYPE,
            main_body.as_bytes(),
        )?;
        check_v2_submission_response(status, &text, &main_q, "main")?;

        let mut total_submitted = 1usize;
        let mut total_answered = main_answers.len();
        let mut questionnaire_ids = vec![main_id.clone()];
        let mut additional_id_opt: Option<String> = None;

        // 5. Fetch & submit additional Roblox questionnaire (retry 409 up to 3 times like Creator Hub).
        let add_url =
            format!("{base}/v2/questionnaires/additional/universes/{universe_id}?localeCode=en_us");
        let mut add_response: Option<Value> = None;
        for attempt in 0..4 {
            let (st, txt) = self.session.get(&add_url)?;
            if (200..300).contains(&st) {
                add_response = parse_json(&txt);
                break;
            }
            if st == 409 && attempt < 3 {
                if !poll_delay.is_zero() {
                    std::thread::sleep(poll_delay);
                }
                continue;
            }
            if st == 409 || st == 404 {
                // No additional questionnaire required for this experience.
                break;
            }
            let why = error_message(&txt)
                .map(|m| format!(": {m}"))
                .unwrap_or_default();
            return Err(Error::new(format!(
                "Fetch additional questionnaire returned HTTP {st}{why}"
            )));
        }

        if let Some(add_env) = add_response {
            if let Some(add_id) = add_env
                .pointer("/questionnaire/id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let add_id = add_id.to_string();
                // Creator Hub fetches the full questionnaire via `/v1/questionnaires/{id}` (which
                // always contains complete sections & metadata); fall back to inline if present.
                let add_q = match self.get_json(
                    &format!("{base}/v1/questionnaires/{add_id}?localeCode=en_us"),
                    "additional questionnaire",
                ) {
                    Ok(full) => parse_questionnaire_envelope(&full)?,
                    Err(e) => parse_questionnaire_envelope(&add_env).map_err(|_| e)?,
                };
                let add_answers = auto_fill_questionnaire(&add_q)?;
                let add_body = json!({
                    "questionnaireId": add_id,
                    "response": { "answers": add_answers },
                })
                .to_string();
                let (st, txt) = self.session.post_csrf(
                    &format!("{base}/v2/responses/{universe_id}/submissions"),
                    JSON_PATCH_CONTENT_TYPE,
                    add_body.as_bytes(),
                )?;
                check_v2_submission_response(st, &txt, &add_q, "additional")?;
                total_submitted += 1;
                total_answered += add_answers.len();
                questionnaire_ids.push(add_id.clone());
                additional_id_opt = Some(add_id);
            }
        }

        // 6. Best-effort V2 preview (checks disableSubmitButton + captures expected rating label).
        let preview_body = json!({
            "universeId": universe_id,
            "questionnaireIds": questionnaire_ids,
        })
        .to_string();
        let preview_guidelines = match self.session.post_csrf(
            &format!("{base}/v2/responses/preview?localeCode=en_us"),
            JSON_PATCH_CONTENT_TYPE,
            preview_body.as_bytes(),
        ) {
            Ok((st, txt)) if (200..300).contains(&st) => parse_preview_response(&txt)?,
            _ => None,
        };

        // 7. Snapshot existing publish statuses before publishing.
        let statuses_url = format!("{base}/v1/responses/{universe_id}/submissions/statuses");
        let existing_status_ids = self
            .get_json(&statuses_url, "questionnaire publish statuses")
            .ok()
            .map(|v| collect_status_ids(&v))
            .unwrap_or_default();

        // 8. Publish all submitted questionnaires.
        let publish_body = json!({
            "universeId": universe_id,
            "questionnaireIds": questionnaire_ids,
        })
        .to_string();
        let (pub_st, pub_txt) = self.session.post_csrf(
            &format!("{base}/v2/responses/publish"),
            JSON_PATCH_CONTENT_TYPE,
            publish_body.as_bytes(),
        )?;
        if !(200..300).contains(&pub_st) {
            let why = error_message(&pub_txt)
                .map(|m| format!(": {m}"))
                .unwrap_or_default();
            return Err(Error::new(format!(
                "Publish maturity questionnaires returned HTTP {pub_st}{why}"
            )));
        }

        // 9. Briefly poll for publish result and refreshed guidelines.
        let mut publish_pending = false;
        let mut guidelines = None;
        for attempt in 0..4 {
            if let Ok(sv) = self.get_json(&statuses_url, "questionnaire publish statuses") {
                let (state, err_msg) = inspect_publish_statuses(
                    &sv,
                    &existing_status_ids,
                    additional_id_opt.as_deref(),
                );
                match state {
                    PublishPollState::Failed => {
                        let why = err_msg
                            .map(|m| format!(": {m}"))
                            .unwrap_or_default();
                        return Err(Error::new(format!(
                            "Roblox failed to publish questionnaire rating{why}"
                        )));
                    }
                    PublishPollState::Assigned => {
                        publish_pending = false;
                        guidelines = self.fetch_age_guidelines(universe_id);
                        break;
                    }
                    PublishPollState::Pending => {
                        publish_pending = true;
                    }
                    PublishPollState::NoneYet => {}
                }
            }
            let fetched = self.fetch_age_guidelines(universe_id);
            if has_rated_guidelines(&fetched) {
                guidelines = fetched;
                publish_pending = false;
                break;
            }
            if attempt < 3 && !poll_delay.is_zero() {
                std::thread::sleep(poll_delay);
            }
        }

        if !has_rated_guidelines(&guidelines) {
            publish_pending = true;
            if preview_guidelines.is_some() {
                guidelines = preview_guidelines;
            }
        }

        Ok(AutoFillQuestionnaireResult {
            questionnaires_submitted: total_submitted,
            questions_answered: total_answered,
            guidelines,
            publish_pending,
        })
    }
}

// ------------------------------------------------------------------ wasm32 (async) client

#[cfg(target_arch = "wasm32")]
impl CloudApi {
    /// Async version of [`CloudApi::auto_fill_experience_questionnaires`] for `wasm32`.
    pub async fn auto_fill_experience_questionnaires_async(
        &self,
        universe_id: u64,
    ) -> Result<AutoFillQuestionnaireResult> {
        if universe_id == 0 {
            return Err(Error::new("Universe ID must be positive."));
        }
        let base = format!("{}/experience-questionnaire", self.ep.apis);

        let latest = self
            .get_json(
                &format!("{base}/v1/questionnaires/{universe_id}/latest"),
                "latest experience questionnaire",
            )
            .await?;
        let main_id = latest
            .get("questionnaireId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::new("Roblox did not return a questionnaireId for this experience."))?
            .to_string();
        let is_legacy = latest
            .get("isLegacyQuestionnaire")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let main_json = self
            .get_json(
                &format!("{base}/v1/questionnaires/{main_id}?localeCode=en_us"),
                "experience questionnaire",
            )
            .await?;
        let main_q = parse_questionnaire_envelope(&main_json)?;
        let main_answers = auto_fill_questionnaire(&main_q)?;

        if is_legacy {
            let body = json!({
                "questionnaireId": main_id,
                "response": { "answers": main_answers },
            })
            .to_string();
            let (status, text) = self
                .session
                .post_csrf_async(
                    &format!("{base}/v1/responses/{universe_id}/submissions"),
                    JSON_PATCH_CONTENT_TYPE,
                    body.as_bytes(),
                    &[],
                )
                .await?;
            if !(200..300).contains(&status) {
                let why = error_message(&text)
                    .map(|m| format!(": {m}"))
                    .unwrap_or_default();
                return Err(Error::new(format!(
                    "Submit maturity questionnaire returned HTTP {status}{why}"
                )));
            }
            let guidelines = self.fetch_age_guidelines_async(universe_id).await;
            return Ok(AutoFillQuestionnaireResult {
                questionnaires_submitted: 1,
                questions_answered: main_answers.len(),
                guidelines,
                publish_pending: false,
            });
        }

        let main_body = json!({
            "questionnaireId": main_id,
            "response": { "answers": main_answers },
        })
        .to_string();
        let (status, text) = self
            .session
            .post_csrf_async(
                &format!("{base}/v2/responses/{universe_id}/submissions"),
                JSON_PATCH_CONTENT_TYPE,
                main_body.as_bytes(),
                &[],
            )
            .await?;
        check_v2_submission_response(status, &text, &main_q, "main")?;

        let mut total_submitted = 1usize;
        let mut total_answered = main_answers.len();
        let mut questionnaire_ids = vec![main_id.clone()];
        let mut additional_id_opt: Option<String> = None;

        let add_url =
            format!("{base}/v2/questionnaires/additional/universes/{universe_id}?localeCode=en_us");
        let mut add_response: Option<Value> = None;
        for attempt in 0..4 {
            let (st, txt) = self.session.get_text_async(&add_url).await?;
            if (200..300).contains(&st) {
                add_response = parse_json(&txt);
                break;
            }
            if st == 409 && attempt < 3 {
                crate::web::web_http::sleep_ms(1000).await;
                continue;
            }
            if st == 409 || st == 404 {
                break;
            }
            let why = error_message(&txt)
                .map(|m| format!(": {m}"))
                .unwrap_or_default();
            return Err(Error::new(format!(
                "Fetch additional questionnaire returned HTTP {st}{why}"
            )));
        }

        if let Some(add_env) = add_response {
            if let Some(add_id) = add_env
                .pointer("/questionnaire/id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let add_id = add_id.to_string();
                let add_q = match self
                    .get_json(
                        &format!("{base}/v1/questionnaires/{add_id}?localeCode=en_us"),
                        "additional questionnaire",
                    )
                    .await
                {
                    Ok(full) => parse_questionnaire_envelope(&full)?,
                    Err(e) => parse_questionnaire_envelope(&add_env).map_err(|_| e)?,
                };
                let add_answers = auto_fill_questionnaire(&add_q)?;
                let add_body = json!({
                    "questionnaireId": add_id,
                    "response": { "answers": add_answers },
                })
                .to_string();
                let (st, txt) = self
                    .session
                    .post_csrf_async(
                        &format!("{base}/v2/responses/{universe_id}/submissions"),
                        JSON_PATCH_CONTENT_TYPE,
                        add_body.as_bytes(),
                        &[],
                    )
                    .await?;
                check_v2_submission_response(st, &txt, &add_q, "additional")?;
                total_submitted += 1;
                total_answered += add_answers.len();
                questionnaire_ids.push(add_id.clone());
                additional_id_opt = Some(add_id);
            }
        }

        let preview_body = json!({
            "universeId": universe_id,
            "questionnaireIds": questionnaire_ids,
        })
        .to_string();
        let preview_guidelines = match self
            .session
            .post_csrf_async(
                &format!("{base}/v2/responses/preview?localeCode=en_us"),
                JSON_PATCH_CONTENT_TYPE,
                preview_body.as_bytes(),
                &[],
            )
            .await
        {
            Ok((st, txt)) if (200..300).contains(&st) => parse_preview_response(&txt)?,
            _ => None,
        };

        let statuses_url = format!("{base}/v1/responses/{universe_id}/submissions/statuses");
        let existing_status_ids = self
            .get_json(&statuses_url, "questionnaire publish statuses")
            .await
            .ok()
            .map(|v| collect_status_ids(&v))
            .unwrap_or_default();

        let publish_body = json!({
            "universeId": universe_id,
            "questionnaireIds": questionnaire_ids,
        })
        .to_string();
        let (pub_st, pub_txt) = self
            .session
            .post_csrf_async(
                &format!("{base}/v2/responses/publish"),
                JSON_PATCH_CONTENT_TYPE,
                publish_body.as_bytes(),
                &[],
            )
            .await?;
        if !(200..300).contains(&pub_st) {
            let why = error_message(&pub_txt)
                .map(|m| format!(": {m}"))
                .unwrap_or_default();
            return Err(Error::new(format!(
                "Publish maturity questionnaires returned HTTP {pub_st}{why}"
            )));
        }

        let mut publish_pending = false;
        let mut guidelines = None;
        for attempt in 0..4 {
            if let Ok(sv) = self
                .get_json(&statuses_url, "questionnaire publish statuses")
                .await
            {
                let (state, err_msg) = inspect_publish_statuses(
                    &sv,
                    &existing_status_ids,
                    additional_id_opt.as_deref(),
                );
                match state {
                    PublishPollState::Failed => {
                        let why = err_msg
                            .map(|m| format!(": {m}"))
                            .unwrap_or_default();
                        return Err(Error::new(format!(
                            "Roblox failed to publish questionnaire rating{why}"
                        )));
                    }
                    PublishPollState::Assigned => {
                        publish_pending = false;
                        guidelines = self.fetch_age_guidelines_async(universe_id).await;
                        break;
                    }
                    PublishPollState::Pending => {
                        publish_pending = true;
                    }
                    PublishPollState::NoneYet => {}
                }
            }
            let fetched = self.fetch_age_guidelines_async(universe_id).await;
            if has_rated_guidelines(&fetched) {
                guidelines = fetched;
                publish_pending = false;
                break;
            }
            if attempt < 3 {
                crate::web::web_http::sleep_ms(1000).await;
            }
        }

        if !has_rated_guidelines(&guidelines) {
            publish_pending = true;
            if preview_guidelines.is_some() {
                guidelines = preview_guidelines;
            }
        }

        Ok(AutoFillQuestionnaireResult {
            questionnaires_submitted: total_submitted,
            questions_answered: total_answered,
            guidelines,
            publish_pending,
        })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use crate::cloud::Endpoints;
    use crate::mock::{MockReply, MockRequest, MockServer};
    use crate::session::{Cookie, Profile, Session};

    fn test_api(srv: &MockServer) -> CloudApi {
        let session = Session::unchecked(
            Cookie::new("test-cookie").unwrap(),
            Profile {
                id: 42,
                name: "Builder".into(),
                display_name: "Builder".into(),
            },
        );
        CloudApi::new(session, Endpoints::mock(&srv.base), None)
    }

    #[test]
    fn auto_fill_picks_game_app_type_skips_violative_and_answers_minimal() {
        let q: Questionnaire = serde_json::from_str(r#"{
            "id": "main-v2",
            "name": "IARC Questionnaire",
            "sections": [{
                "id": "sec-app-type",
                "name": "App Type",
                "questions": [{
                    "type": "RadioButtonQuestion",
                    "id": "q-app-type",
                    "text": "Select the type of experience",
                    "options": [
                        {
                            "id": "opt-violative",
                            "text": "Game (Violative)",
                            "metadata": { "ViolativeOption": "true" },
                            "childSections": []
                        },
                        {
                            "id": "cee6d2e0-8b28-6bc3-a803-cad77d80037d",
                            "text": "Game",
                            "childSections": []
                        },
                        {
                            "id": "opt-util",
                            "text": "Utility / Non-Game",
                            "childSections": [{
                                "id": "sec-util",
                                "name": "Util",
                                "questions": [{
                                    "type": "RadioButtonQuestion",
                                    "id": "q-util-only",
                                    "text": "Utility question",
                                    "options": [{ "id": "u1", "text": "No" }]
                                }]
                            }]
                        },
                        {
                            "id": "opt-game",
                            "text": "Game",
                            "childSections": [{
                                "id": "sec-violence",
                                "name": "Violence",
                                "questions": [
                                    {
                                        "type": "RadioButtonQuestion",
                                        "id": "q-violence",
                                        "text": "Does your experience contain violence?",
                                        "options": [
                                            {
                                                "id": "opt-v-yes",
                                                "text": "Yes",
                                                "metadata": {
                                                    "content-descriptor": "violence",
                                                    "content-descriptor-contains": "true"
                                                },
                                                "childQuestions": [{
                                                    "type": "RadioButtonQuestion",
                                                    "id": "q-violence-intensity",
                                                    "text": "How intense?",
                                                    "options": [{ "id": "mild", "text": "Mild" }]
                                                }]
                                            },
                                            {
                                                "id": "opt-v-no",
                                                "text": "No",
                                                "metadata": {
                                                    "content-descriptor": "violence",
                                                    "content-descriptor-contains": "false"
                                                }
                                            }
                                        ]
                                    },
                                    {
                                        "type": "CheckBoxQuestion",
                                        "id": "q-interactive",
                                        "text": "Which interactive elements appear?",
                                        "options": [
                                            { "id": "cb-purchases", "text": "In-app purchases" },
                                            { "id": "cb-none", "text": "None of the above" }
                                        ]
                                    }
                                ]
                            }]
                        }
                    ]
                }]
            }]
        }"#)
        .unwrap();

        let answers = auto_fill_questionnaire(&q).unwrap();
        assert_eq!(
            answers,
            vec![
                QuestionnaireAnswer {
                    question_id: "q-app-type".into(),
                    value: "\"opt-game\"".into(),
                },
                QuestionnaireAnswer {
                    question_id: "q-violence".into(),
                    value: "\"opt-v-no\"".into(),
                },
                QuestionnaireAnswer {
                    question_id: "q-interactive".into(),
                    value: "[\"cb-none\"]".into(),
                },
            ]
        );
    }

    #[test]
    fn auto_fill_v2_submits_main_and_additional_and_publishes() {
        let log: Arc<Mutex<Vec<(String, String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let log_c = log.clone();
        let published = Arc::new(Mutex::new(false));
        let pub_c = published.clone();
        let add_attempts = Arc::new(Mutex::new(0usize));
        let add_c = add_attempts.clone();

        let srv = MockServer::start(Arc::new(move |req: &MockRequest| {
            let body_json = serde_json::from_slice::<Value>(&req.body).unwrap_or(Value::Null);
            log_c
                .lock()
                .unwrap()
                .push((req.method.clone(), req.path.clone(), body_json));

            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/apis/experience-questionnaire/v1/questionnaires/777/latest") => {
                    MockReply::json(
                        200,
                        r#"{"questionnaireId":"iarc-1","isOverEighteenQuestionnaire":false,"isLegacyQuestionnaire":false}"#,
                    )
                }
                ("GET", p) if p.starts_with("/apis/experience-questionnaire/v1/questionnaires/iarc-1") => {
                    MockReply::json(
                        200,
                        r#"{"questionnaire":{"id":"iarc-1","name":"IARC","sections":[{"id":"s1","name":"Content","questions":[{"type":"RadioButtonQuestion","id":"q1","text":"Violence?","options":[{"id":"y1","text":"Yes"},{"id":"n1","text":"No"}]}]}]}}"#,
                    )
                }
                ("POST", "/apis/experience-questionnaire/v2/responses/777/submissions") => {
                    MockReply::json(200, r#"{"submissionId":"sub-1","isValid":true,"failures":[]}"#)
                }
                ("GET", p)
                    if p.starts_with(
                        "/apis/experience-questionnaire/v2/questionnaires/additional/universes/777",
                    ) =>
                {
                    let mut n = add_c.lock().unwrap();
                    *n += 1;
                    if *n == 1 {
                        // Simulate transient 409 right after main submission.
                        MockReply::json(409, r#"{"message":"not ready"}"#)
                    } else {
                        MockReply::json(200, r#"{"questionnaire":{"id":"rbx-add-1"}}"#)
                    }
                }
                ("GET", p) if p.starts_with("/apis/experience-questionnaire/v1/questionnaires/rbx-add-1") => {
                    MockReply::json(
                        200,
                        r#"{"questionnaire":{"id":"rbx-add-1","name":"Roblox Additional","sections":[{"id":"s2","name":"Compliance","questions":[{"type":"RadioButtonQuestion","id":"q2","text":"Paid random items?","options":[{"id":"y2","text":"Yes","metadata":{"content-descriptor":"paid-random-items","content-descriptor-contains":"true"}},{"id":"n2","text":"No","metadata":{"content-descriptor":"paid-random-items","content-descriptor-contains":"false"}}]}]}]}}"#,
                    )
                }
                ("POST", p) if p.starts_with("/apis/experience-questionnaire/v2/responses/preview") => {
                    MockReply::json(
                        200,
                        r#"{"ageRecommendationDetails":{"summary":{"ageRecommendation":{"displayName":"Minimal","minimumAge":5}}}}"#,
                    )
                }
                ("GET", "/apis/experience-questionnaire/v1/responses/777/submissions/statuses") => {
                    if *pub_c.lock().unwrap() {
                        MockReply::json(
                            200,
                            r#"{"statuses":[{"id":2,"robloxQuestionnaireId":"rbx-add-1","externalState":"assigned"}]}"#,
                        )
                    } else {
                        MockReply::json(200, r#"{"statuses":[{"id":1,"externalState":"assigned"}]}"#)
                    }
                }
                ("POST", "/apis/experience-questionnaire/v2/responses/publish") => {
                    *pub_c.lock().unwrap() = true;
                    MockReply::json(200, r#"{}"#)
                }
                ("POST", "/apis/experience-guidelines-service/v1beta1/multi-age-recommendation") => {
                    MockReply::json(
                        200,
                        r#"{"ageRecommendationDetailsByUniverse":[{"universeId":777,"ageRecommendationDetails":{"ageRecommendationSummary":{"ageRecommendation":{"contentMaturity":"minimal","displayName":"Minimal"}}}}]}"#,
                    )
                }
                _ => MockReply::json(404, "{}"),
            }
        }))
        .unwrap();

        let api = test_api(&srv);
        let res = api
            .auto_fill_experience_questionnaires_with_delay(777, Duration::ZERO)
            .expect("v2 auto-fill succeeded");
        assert_eq!(res.questionnaires_submitted, 2);
        assert_eq!(res.questions_answered, 2);
        assert!(!res.publish_pending);
        assert_eq!(res.guidelines.as_ref().unwrap().display_name, "Minimal");
        assert_eq!(
            res.summary_text(),
            "Submitted 2 questionnaires (2 answers) — Content Maturity: Minimal."
        );

        let calls = log.lock().unwrap();
        let pub_call = calls
            .iter()
            .find(|(m, p, _)| m == "POST" && p == "/apis/experience-questionnaire/v2/responses/publish")
            .expect("publish called");
        assert_eq!(pub_call.2["universeId"], 777);
        assert_eq!(pub_call.2["questionnaireIds"], json!(["iarc-1", "rbx-add-1"]));
    }

    #[test]
    fn auto_fill_v1_legacy_submits_directly() {
        let submitted = Arc::new(Mutex::new(Value::Null));
        let sub_c = submitted.clone();

        let srv = MockServer::start(Arc::new(move |req: &MockRequest| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/apis/experience-questionnaire/v1/questionnaires/88/latest") => {
                MockReply::json(
                    200,
                    r#"{"questionnaireId":"legacy-1","isLegacyQuestionnaire":true}"#,
                )
            }
            ("GET", p) if p.starts_with("/apis/experience-questionnaire/v1/questionnaires/legacy-1") => {
                MockReply::json(
                    200,
                    r#"{"questionnaire":{"id":"legacy-1","name":"Legacy","sections":[{"id":"s1","name":"General","questions":[{"type":"RadioButtonQuestion","id":"q1","text":"Blood?","options":[{"id":"y","text":"Yes"},{"id":"n","text":"No"}]}]}]}}"#,
                )
            }
            ("POST", "/apis/experience-questionnaire/v1/responses/88/submissions") => {
                *sub_c.lock().unwrap() = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                MockReply::json(200, r#"{"submissionId":"legacy-sub"}"#)
            }
            ("POST", "/apis/experience-guidelines-service/v1beta1/multi-age-recommendation") => {
                MockReply::json(
                    200,
                    r#"{"ageRecommendationDetailsByUniverse":[{"universeId":88,"ageRecommendationDetails":{"ageRecommendationSummary":{"ageRecommendation":{"contentMaturity":"minimal","displayName":"Minimal"}}}}]}"#,
                )
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();

        let api = test_api(&srv);
        let res = api
            .auto_fill_experience_questionnaires_with_delay(88, Duration::ZERO)
            .expect("v1 auto-fill succeeded");
        assert_eq!(res.questionnaires_submitted, 1);
        assert_eq!(res.questions_answered, 1);
        assert_eq!(res.guidelines.as_ref().unwrap().display_name, "Minimal");
        let body = submitted.lock().unwrap();
        assert_eq!(body["questionnaireId"], "legacy-1");
        assert_eq!(body["response"]["answers"][0]["questionId"], "q1");
        assert_eq!(body["response"]["answers"][0]["value"], "\"n\"");
    }

    #[test]
    fn auto_fill_v2_surfaces_validation_failure() {
        let srv = MockServer::start(Arc::new(move |req: &MockRequest| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/apis/experience-questionnaire/v1/questionnaires/99/latest") => {
                MockReply::json(200, r#"{"questionnaireId":"iarc-99","isLegacyQuestionnaire":false}"#)
            }
            ("GET", p) if p.starts_with("/apis/experience-questionnaire/v1/questionnaires/iarc-99") => {
                MockReply::json(
                    200,
                    r#"{"questionnaire":{"id":"iarc-99","name":"IARC","sections":[{"id":"s1","name":"S","questions":[{"type":"RadioButtonQuestion","id":"q-bad","text":"Bad question?","options":[{"id":"a","text":"No"}]}]}]}}"#,
                )
            }
            ("POST", "/apis/experience-questionnaire/v2/responses/99/submissions") => {
                MockReply::json(
                    200,
                    r#"{"isValid":false,"failures":[{"questionId":"q-bad","reasons":["Required"]}]}"#,
                )
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();

        let api = test_api(&srv);
        let err = api
            .auto_fill_experience_questionnaires_with_delay(99, Duration::ZERO)
            .unwrap_err();
        assert!(err.0.contains("q-bad") && err.0.contains("Required"), "{err}");
    }

    #[test]
    fn auto_fill_prefers_compliant_option_when_no_negative_choice_exists() {
        let q: Questionnaire = serde_json::from_str(r#"{
            "id": "comp-1",
            "name": "Compliance",
            "sections": [{
                "id": "s1",
                "name": "Regional Compliance",
                "questions": [{
                    "type": "RadioButtonQuestion",
                    "id": "q-policy",
                    "text": "How do you handle regional compliance?",
                    "options": [
                        {
                            "id": "opt-ignore",
                            "text": "Restrict experience globally",
                            "metadata": { "compliance-api-respected": "false" }
                        },
                        {
                            "id": "opt-comply",
                            "text": "Use PolicyService API",
                            "metadata": { "compliance-api-respected": "true" }
                        }
                    ]
                }]
            }]
        }"#)
        .unwrap();

        let answers = auto_fill_questionnaire(&q).unwrap();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0].question_id, "q-policy");
        assert_eq!(answers[0].value, "\"opt-comply\"");
    }

    #[test]
    fn auto_fill_v2_pending_publish_uses_preview_rating_and_no_additional_409() {
        let srv = MockServer::start(Arc::new(move |req: &MockRequest| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/apis/experience-questionnaire/v1/questionnaires/101/latest") => {
                MockReply::json(200, r#"{"questionnaireId":"iarc-101","isLegacyQuestionnaire":false}"#)
            }
            ("GET", p) if p.starts_with("/apis/experience-questionnaire/v1/questionnaires/iarc-101") => {
                MockReply::json(
                    200,
                    r#"{"questionnaire":{"id":"iarc-101","name":"IARC","sections":[{"id":"s1","name":"Content","questions":[{"type":"RadioButtonQuestion","id":"q1","text":"Fear?","options":[{"id":"y","text":"Yes"},{"id":"n","text":"No"}]}]}]}}"#,
                )
            }
            ("POST", "/apis/experience-questionnaire/v2/responses/101/submissions") => {
                MockReply::json(200, r#"{"submissionId":"sub-101","isValid":true}"#)
            }
            ("GET", p) if p.starts_with("/apis/experience-questionnaire/v2/questionnaires/additional/universes/101") => {
                MockReply::json(409, r#"{"message":"no additional questionnaire"}"#)
            }
            ("POST", p) if p.starts_with("/apis/experience-questionnaire/v2/responses/preview") => {
                MockReply::json(
                    200,
                    r#"{"ageRecommendationDetails":{"summary":{"ageRecommendation":{"displayName":"Minimal","minimumAge":5}}}}"#,
                )
            }
            ("GET", "/apis/experience-questionnaire/v1/responses/101/submissions/statuses") => {
                MockReply::json(200, r#"{"statuses":[{"id":5,"externalState":"pending"}]}"#)
            }
            ("POST", "/apis/experience-questionnaire/v2/responses/publish") => {
                MockReply::json(200, r#"{}"#)
            }
            ("POST", "/apis/experience-guidelines-service/v1beta1/multi-age-recommendation") => {
                MockReply::json(
                    200,
                    r#"{"ageRecommendationDetailsByUniverse":[{"universeId":101,"ageRecommendationDetails":{"ageRecommendationSummary":{"ageRecommendation":{"contentMaturity":"unrated","displayName":"Unrated"}}}}]}"#,
                )
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();

        let api = test_api(&srv);
        let res = api
            .auto_fill_experience_questionnaires_with_delay(101, Duration::ZERO)
            .expect("v2 pending publish succeeded");
        assert_eq!(res.questionnaires_submitted, 1);
        assert_eq!(res.questions_answered, 1);
        assert!(res.publish_pending);
        assert_eq!(res.guidelines.as_ref().unwrap().display_name, "Minimal");
    }
}
