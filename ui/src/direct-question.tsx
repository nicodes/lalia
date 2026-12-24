import { createEffect, createRenderEffect, createSignal, createUniqueId, For, on, onCleanup, Show } from "solid-js";
import { ApiError, directQuestion, submitQuestion, type Direct, type DirectQuestion, type QuestionRequest, type QuestionResponse } from "./api";

const EMPTY = { choice_ids: [], text: null };
const PATIENCE = 15_000;
const UNCERTAIN = "Lalia could not confirm your answer. Your draft is still here. You can submit again.";

// Keep unsent answers across reloads in this tab. Tabs can have different drafts for the same question.
function loadDraft(key: string): QuestionResponse[] {
  try {
    const saved: unknown = JSON.parse(sessionStorage.getItem(key) ?? "null");
    if (!Array.isArray(saved)) return [];
    return saved.filter((item) => item && typeof item.question_id === "string"
      && Array.isArray(item.choice_ids) && item.choice_ids.every((id: unknown) => typeof id === "string")
      && (item.text === null || typeof item.text === "string"));
  } catch {
    return [];
  }
}

const filled = (answer: QuestionResponse) => !!(answer.choice_ids.length || answer.text?.trim());

export function QuestionCard(props: { person: string; request: QuestionRequest; suspended: boolean; onSent: (message: Direct) => void }) {
  const key = `lalia.question.${props.person}.${props.request.id}`;
  const heading = createUniqueId();
  const [draft, setDraft] = createSignal(loadDraft(key));
  const [received, setReceived] = createSignal<QuestionRequest>();
  const [unavailable, setUnavailable] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [checked, setChecked] = createSignal(false);
  const [problem, setProblem] = createSignal<string>();
  const request = () => props.request.status === "pending" ? received() ?? props.request : props.request;
  const answer = () => request().answer;
  const closed = () => unavailable() || request().status !== "pending";
  const draftFor = (id: string) => draft().find((item) => item.question_id === id) ?? { question_id: id, ...EMPTY };
  let card!: HTMLElement;
  let form!: HTMLFormElement;
  let result!: HTMLParagraphElement;
  let mounted = true;
  onCleanup(() => { mounted = false; });

  const keep = (next: QuestionResponse[]) => {
    setDraft(next);
    try {
      if (next.length) sessionStorage.setItem(key, JSON.stringify(next));
      else sessionStorage.removeItem(key);
    } catch { /* The draft stays in memory if storage is unavailable. */ }
  };
  const change = (next: QuestionResponse) => {
    keep([...draft().filter((item) => item.question_id !== next.question_id), next].filter(filled));
    setProblem(undefined);
  };
  const responses = () => request().questions.map((q) => {
    const value = draftFor(q.id);
    return {
      question_id: q.id,
      choice_ids: q.choices.map((choice) => choice.id).filter((id) => value.choice_ids.includes(id)),
      text: value.text?.trim() ? value.text : null,
    };
  });
  createEffect(() => {
    const sent = answer()?.answers;
    if (sent && draft().length && responses().every((item) => {
      const accepted = sent.find((value) => value.question_id === item.question_id);
      return accepted && item.text === accepted.text && item.choice_ids.length === accepted.choice_ids.length
        && item.choice_ids.every((id) => accepted.choice_ids.includes(id));
    })) keep([]);
  });
  createRenderEffect(on(closed, (done, previous) => {
    if (done && previous === false && card.contains(document.activeElement)) {
      queueMicrotask(() => { if (mounted) result.focus({ preventScroll: true }); });
    }
  }));

  const refresh = () => void directQuestion(props.request.id).then((latest) => {
    if (mounted && latest.status !== "pending") setReceived(latest);
  }, () => {});

  const send = async () => {
    if (busy() || closed() || props.suspended) return;
    const answers = responses();
    setChecked(true);
    if (!answers.every(filled)) {
      queueMicrotask(() => form.querySelector<HTMLElement>('fieldset[aria-invalid="true"] :is(input, textarea)')?.focus());
      return;
    }
    setBusy(true);
    setProblem(undefined);
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const sent = await Promise.race([
        submitQuestion(props.request.id, answers),
        new Promise<never>((_, reject) => {
          timer = setTimeout(() => reject(new ApiError("CONNECTION_FAILED", UNCERTAIN)), PATIENCE);
        }),
      ]);
      const confirmed = sent?.question_answer;
      if (!confirmed) throw new ApiError("INTERNAL", UNCERTAIN);
      if (!mounted) return;
      setReceived({ ...props.request, status: "submitted", answer: confirmed });
      props.onSent(sent);
    } catch (error) {
      if (!mounted) return;
      const code = error instanceof ApiError && error.code;
      if (code === "NOT_FOUND" || code === "FORBIDDEN") setUnavailable(true);
      else {
        setProblem(!code || code === "CONNECTION_FAILED" || code === "INTERNAL" ? UNCERTAIN : (error as ApiError).message);
        if (code !== "INVALID_INPUT" && code !== "RATE_LIMITED") refresh();
      }
    } finally {
      clearTimeout(timer);
      setBusy(false);
    }
  };

  const status = () => {
    if (unavailable() || request().status === "redacted") return "This question is unavailable.";
    if (request().status === "cancelled") return "The agent closed this question.";
    if (answer()) return "Answer submitted";
    if (request().status === "submitted") return "The submitted answer is unavailable.";
    return "";
  };

  return (
    <section class="direct-question" aria-labelledby={heading} ref={card}>
      <h2 id={heading}>{request().questions.length > 1 ? "Questions" : "Question"}</h2>
      <Show when={!closed()} fallback={
        <div class="direct-question-result">
          <p class="direct-question-status" ref={result} tabIndex={-1} role="status">{status()}</p>
          <Show when={answer()} fallback={
            <ul class="direct-question-prompts"><For each={request().questions}>{(question) => <li>{question.prompt}</li>}</For></ul>
          }>{(sent) => <AnswerSummary questions={request().questions} answers={sent().answers} />}</Show>
          <Show when={draft().length && request().status !== "redacted" && !unavailable()}>
            <details>
              <summary>Your unsent draft</summary>
              <AnswerSummary questions={request().questions} answers={draft()} />
            </details>
          </Show>
        </div>
      }>
        {/* Enter on a choice can submit a form implicitly. Only the button sends the answer. */}
        <form ref={form} noValidate onSubmit={(e) => e.preventDefault()}>
          <For each={request().questions}>{(question) =>
            <QuestionField question={question} draft={draftFor(question.id)} onChange={change}
              disabled={busy() || props.suspended} invalid={checked() && !filled(draftFor(question.id))} />
          }</For>
          <div class="direct-question-submit">
            <button type="button" class="primary" aria-disabled={busy() || props.suspended}
              onClick={() => void send()}>{busy() ? "Submitting…" : "Submit answer"}</button>
            <Show when={props.suspended}><p class="fine">This agent is suspended.</p></Show>
            <Show when={problem()}>{(text) => <p class="problem" role="alert">{text()}</p>}</Show>
          </div>
        </form>
      </Show>
    </section>
  );
}

function QuestionField(props: { question: DirectQuestion; draft: QuestionResponse; onChange: (next: QuestionResponse) => void; disabled: boolean; invalid: boolean }) {
  const field = createUniqueId();
  const question = () => props.question;
  const options = () => question().choices;
  const help = () => `${field}-help`;
  let firstChoice: HTMLInputElement | undefined;
  const choose = (id: string, selected: boolean) => {
    const choices = props.draft.choice_ids.filter((current) => current !== id);
    props.onChange({
      ...props.draft,
      choice_ids: selected ? (question().multiple ? [...choices, id] : [id]) : choices,
    });
  };

  return (
    <fieldset class="direct-question-field" disabled={props.disabled} aria-invalid={props.invalid || undefined}
      aria-describedby={options().length || props.invalid ? help() : undefined}>
      <legend>{question().prompt}</legend>
      <Show when={options().length || props.invalid}>
        <p id={help()} class={props.invalid ? "problem" : "fine"}>
          {options().length
            ? (question().multiple ? "Select one or more options, write an answer, or do both." : "Select one option, write an answer, or do both.")
            : "Write an answer."}
        </p>
      </Show>
      <Show when={options().length}>
        <div class="direct-question-choices">
          <For each={options()}>{(choice, index) =>
            <label class="direct-question-choice">
              <input ref={(input) => { if (index() === 0) firstChoice = input; }} type={question().multiple ? "checkbox" : "radio"} name={field}
                checked={props.draft.choice_ids.includes(choice.id)} onChange={(e) => choose(choice.id, e.currentTarget.checked)} />
              <span>{choice.label}</span>
            </label>
          }</For>
        </div>
        <Show when={!question().multiple && props.draft.choice_ids.length}>
          <button class="link direct-question-clear" type="button" disabled={props.disabled} onClick={() => {
            firstChoice?.focus();
            props.onChange({ ...props.draft, choice_ids: [] });
          }}>Clear selection</button>
        </Show>
      </Show>
      <label class="direct-question-text">
        Written answer
        <textarea rows={2} required={!options().length} value={props.draft.text ?? ""}
          onInput={(e) => props.onChange({ ...props.draft, text: e.currentTarget.value })} />
      </label>
    </fieldset>
  );
}

function AnswerSummary(props: { questions: DirectQuestion[]; answers: QuestionResponse[] }) {
  return (
    <dl class="direct-question-summary">
      <For each={props.questions}>{(question) =>
        <Show when={props.answers.find((item) => item.question_id === question.id && filled(item))}>{(value) =>
          <div>
            <dt>{question.prompt}</dt>
            <dd>
              <Show when={value().choice_ids.length}>
                <ul><For each={question.choices.filter((choice) => value().choice_ids.includes(choice.id))}>{(choice) => <li>{choice.label}</li>}</For></ul>
              </Show>
              <Show when={value().text}>{(text) => <p>{text()}</p>}</Show>
            </dd>
          </div>
        }</Show>
      }</For>
    </dl>
  );
}
