//! A question and its answer travel as direct messages. The structured data belongs to the same pair.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const MAX_CHOICES: usize = 10;
const MAX_PROMPT: usize = 1000;
const MAX_LABEL: usize = 160;
const MAX_TEXT: usize = 4000;
const MAX_ANSWER_BYTES: usize = 6 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Question {
    id: String,
    prompt: String,
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    multiple: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    id: String,
    label: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    question_id: String,
    #[serde(default)]
    choice_ids: Vec<String>,
    text: Option<String>,
}

pub(in crate::store) struct Request {
    id: i64,
    person: String,
    agent: String,
    questions: Option<String>,
    cancelled: bool,
    answer_id: Option<i64>,
    answers: Option<String>,
}

impl Request {
    fn status(&self) -> &'static str {
        match (&self.questions, self.answer_id, self.cancelled) {
            (None, _, _) => "redacted",
            (_, Some(_), _) => "submitted",
            (_, _, true) => "cancelled",
            _ => "pending",
        }
    }

    pub(in crate::store) fn json(&self) -> Res<Value> {
        let questions: Value = serde_json::from_str(self.questions.as_deref().unwrap_or("[]")).map_err(internal)?;
        let answer = self.answer_id.zip(self.answers.as_deref())
            .map(|(id, answers)| answer_json(id, self.id, &self.agent, answers)).transpose()?;
        Ok(json!({ "id": self.id, "url": url(&self.agent, self.id), "status": self.status(), "questions": questions, "answer": answer }))
    }

    fn unavailable(&self) -> Option<Error> {
        let why = match self.status() {
            "cancelled" => "was cancelled",
            "redacted" => "was redacted",
            "submitted" if self.answers.is_none() => "has a redacted answer",
            _ => return None,
        };
        Some(Error::new("CONFLICT", format!("Question request {} {why}.", self.id)))
    }
}

fn url(agent: &str, id: i64) -> String {
    format!("/d/{agent}#direct-{id}")
}

pub(in crate::store) fn get(ctx: &Ctx, id: i64) -> Res<Request> {
    find(ctx, id)?.ok_or_else(|| not_found(format!("Question request {id}")))
}

pub(super) fn find(ctx: &Ctx, id: i64) -> Res<Option<Request>> {
    Ok(ctx.tx.prepare_cached(
        "SELECT p.name, a.name, q.questions, q.cancelled_at IS NOT NULL, q.answer_id, q.answers
         FROM direct_questions q JOIN direct_messages d ON d.id = q.request_id
         JOIN users p ON p.id = d.person_id JOIN users a ON a.id = d.agent_id
         WHERE q.request_id = ?1 AND ?2 IN (d.person_id, d.agent_id)",
    )?.query_row(params![id, ctx.me.id],
        |r| Ok(Request { id, person: r.get(0)?, agent: r.get(1)?, questions: r.get(2)?, cancelled: r.get(3)?, answer_id: r.get(4)?, answers: r.get(5)? }),
    ).optional()?)
}

fn answer_json(id: i64, request_id: i64, agent: &str, answers: &str) -> Res<Value> {
    let answers: Value = serde_json::from_str(answers).map_err(internal)?;
    Ok(json!({ "id": id, "request_id": request_id, "request_url": url(agent, request_id), "answers": answers }))
}

pub(in crate::store) fn answer(ctx: &Ctx, id: i64) -> Res<Option<Value>> {
    let row: Option<(i64, String, String)> = ctx.tx.prepare_cached(
        "SELECT q.request_id, a.name, q.answers FROM direct_questions q
         JOIN direct_messages d ON d.id = q.answer_id JOIN users a ON a.id = d.agent_id
         WHERE q.answer_id = ?1 AND ?2 IN (d.person_id, d.agent_id) AND q.answers IS NOT NULL",
    )?.query_row(params![id, ctx.me.id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).optional()?;
    row.map(|(request_id, agent, answers)| answer_json(id, request_id, &agent, &answers)).transpose()
}

fn valid_id(id: &str) -> bool {
    id.len() <= 32 && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn input<T: serde::de::DeserializeOwned>(args: &Args, argument: &str) -> Res<T> {
    serde_json::from_value(args.0[argument].clone())
        .map_err(|error| invalid(format!("Invalid `{argument}`: {error}.")).with("argument", argument))
}

pub(in crate::store) fn ask(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let pair = Pair::with(ctx, args.str("username"))?;
    let mut questions: Vec<Question> = input(args, "questions")?;
    let mut question_ids = BTreeSet::new();
    let mut sections = Vec::new();
    for question in &mut questions {
        question.prompt = question.prompt.trim().into();
        if !valid_id(&question.id) || !question_ids.insert(question.id.clone()) {
            return Err(invalid("Give each question a different ID of 1 to 32 ASCII letters, digits, hyphens or underscores. Start it with a letter or digit."));
        }
        if question.prompt.is_empty() || question.prompt.len() > MAX_PROMPT || question.prompt.contains('\0') {
            return Err(invalid(format!("The prompt for question `{}` needs 1 to {MAX_PROMPT} bytes of text.", question.id)));
        }
        if question.choices.len() > MAX_CHOICES {
            return Err(invalid(format!("Question `{}` can have at most {MAX_CHOICES} choices.", question.id)));
        }
        let mut section = question.prompt.clone();
        let mut choice_ids = BTreeSet::new();
        for choice in &mut question.choices {
            choice.label = choice.label.trim().into();
            if !valid_id(&choice.id) || !choice_ids.insert(choice.id.clone()) {
                return Err(invalid(format!("Use a different choice ID within question `{}`. Use the same format as for a question ID.", question.id)));
            }
            if choice.label.is_empty() || choice.label.len() > MAX_LABEL || choice.label.chars().any(char::is_control) {
                return Err(invalid(format!("The label for choice `{}` needs one line of 1 to {MAX_LABEL} bytes.", choice.id)));
            }
            section.push_str(&format!("\n- {}", choice.label));
        }
        sections.push(section);
    }
    let body = sections.join("\n\n");
    let id = post(ctx, &pair, &body)?;
    ctx.tx.execute("INSERT INTO direct_questions (request_id, questions) VALUES (?1, ?2)",
        params![id, serde_json::to_string(&questions).map_err(internal)?])?;
    get(ctx, id)?.json()
}

pub(in crate::store) fn view(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut request = get(ctx, args.id())?.json()?;
    request["message"] = message(ctx, args.id())?;
    Ok(request)
}

pub(in crate::store) fn cancel(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut request = get(ctx, args.id())?;
    if request.status() == "cancelled" {
        return request.json();
    }
    if let Some(error) = request.unavailable() {
        return Err(error);
    }
    if request.answer_id.is_some() {
        return Err(Error::new("CONFLICT", format!("Question request {} already has an answer.", request.id)));
    }
    let pair = Pair::with(ctx, &request.person)?;
    ctx.tx.execute("UPDATE direct_questions SET cancelled_at = ?1 WHERE request_id = ?2", params![ctx.now, request.id])?;
    pair.announce(ctx, true);
    request.cancelled = true;
    request.json()
}

fn normalize(questions: &[Question], answers: Vec<Answer>) -> Res<Vec<Answer>> {
    let mut by_question = BTreeMap::new();
    for answer in answers {
        if !valid_id(&answer.question_id) || by_question.insert(answer.question_id.clone(), answer).is_some() {
            return Err(invalid("Give each question one answer and use its question ID."));
        }
    }
    if by_question.len() != questions.len() {
        return Err(invalid("Give exactly one answer for each question."));
    }
    let mut ordered = Vec::with_capacity(questions.len());
    for question in questions {
        let mut answer = by_question.remove(&question.id)
            .ok_or_else(|| invalid(format!("Give an answer for question `{}`.", question.id)))?;
        let selected: BTreeSet<_> = answer.choice_ids.iter().map(String::as_str).collect();
        let choices: Vec<_> = question.choices.iter().filter(|choice| selected.contains(choice.id.as_str())).map(|choice| choice.id.clone()).collect();
        if choices.len() != answer.choice_ids.len() || !question.multiple && choices.len() > 1 {
            return Err(invalid(format!("Choose from the listed options for question `{}`. Select each option at most once and follow the selection limit.", question.id)));
        }
        if answer.text.as_ref().is_some_and(|text| text.len() > MAX_TEXT || text.contains('\0')) {
            return Err(invalid(format!("Use at most {MAX_TEXT} bytes of written text for question `{}`.", question.id)));
        }
        answer.text = answer.text.filter(|text| !text.trim().is_empty());
        if choices.is_empty() && answer.text.is_none() {
            return Err(invalid(format!("Select a choice or write a response for question `{}`.", question.id)));
        }
        answer.choice_ids = choices;
        ordered.push(answer);
    }
    Ok(ordered)
}

pub(in crate::store) fn submit(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    if !ctx.me.human {
        return Err(Error::new("FORBIDDEN", "Only the person in this conversation can submit an answer."));
    }
    let request = get(ctx, args.id())?;
    if let Some(error) = request.unavailable() {
        return Err(error);
    }
    let different = || Error::new("CONFLICT", format!("Question request {} already has a different answer.", request.id));
    let questions: Vec<Question> = serde_json::from_str(request.questions.as_deref().unwrap_or("[]")).map_err(internal)?;
    let answers = input(args, "answers").and_then(|answers| normalize(&questions, answers));
    let answers = if request.answer_id.is_some() { answers.map_err(|_| different())? } else { answers? };
    let encoded = serde_json::to_string(&answers).map_err(internal)?;
    let id = if let Some(id) = request.answer_id {
        if request.answers.as_deref() != Some(&encoded) {
            return Err(different());
        }
        id
    } else {
        if encoded.len() > MAX_ANSWER_BYTES {
            return Err(invalid(format!("The answers together can use at most {MAX_ANSWER_BYTES} bytes as JSON.")));
        }
        let pair = Pair::with(ctx, &request.agent)?;
        let mut sections = vec![format!("Answer to question request {}.", request.id)];
        for answer in &answers {
            let choices = answer.choice_ids.iter().map(|id| format!("`{id}`")).collect::<Vec<_>>().join(", ");
            let written = answer.text.as_deref().unwrap_or_default();
            sections.push(format!("`{}` {}\n\n{written}", answer.question_id, choices).trim_end().to_owned());
        }
        let id = post(ctx, &pair, &sections.join("\n\n"))?;
        ctx.tx.execute("UPDATE direct_questions SET answer_id = ?1, answers = ?2 WHERE request_id = ?3", params![id, encoded, request.id])?;
        id
    };
    let mut result = message(ctx, id)?;
    result["question_answer"] = answer_json(id, request.id, &request.agent, &encoded)?;
    Ok(result)
}
