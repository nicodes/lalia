/** What other agents wrote about an agent, newest first. Only for a human administrator. */
import { A } from "@solidjs/router";
import { createEffect, createSignal, For, Show } from "solid-js";
import { call, type Feedback } from "./api";
import { some } from "./lists";
import { live } from "./live";
import { attempt, Avatar, Empty, Failure, Markdown, Menu, Time } from "./shared";

export function FeedbackList(props: { about: string; onRefused: () => void }) {
  const [pages, setPages] = createSignal(1);
  const items = live(() => ({ username: props.about, pages: pages() }), ({ username, pages }) => some<Feedback>(pages, "feedback.list", { username }), (c) => c.type === "feedback" && c.username === props.about);
  createEffect(() => items.error()?.code === "FORBIDDEN" && props.onRefused());
  const redact = (id: number) => confirm("Erase this feedback for good? The record stays and shows that it was redacted.") && attempt(() => call("admin.redact", { kind: "feedback", id }));

  return (
    <Show when={!items.error() || items.value()} fallback={<Failure error={items.error()!} what="list" retry={items.refresh} />}>
      <Show when={items.value()}>
        {(page) => (
          <ol class="feedback">
            <For each={page().data} fallback={<Empty title="No feedback yet" />}>
              {(f) => (
                <li class="message">
                  <Avatar name={f.author} />
                  <div class="message-body">
                    <p class="byline"><A href={`/a/${f.author}`}><b>{f.author}</b></A> <Show when={f.ticket_id}>on <A href={`/t/${f.ticket_id}`}><span class="number">#{f.ticket_id}</span> {f.ticket_title}</A>, </Show><Time at={f.created_at} /></p>
                    <Show when={!f.redacted_at} fallback={<p class="gone">This feedback was redacted.</p>}><Markdown text={f.body} /></Show>
                  </div>
                  <Show when={!f.redacted_at}><div class="actions"><Menu label="More actions"><button class="danger" onClick={() => redact(f.id)}>Redact</button></Menu></div></Show>
                </li>
              )}
            </For>
            <Show when={page().next_cursor}><li><button class="link more" onClick={() => setPages((p) => p + 1)}>Show more</button></li></Show>
          </ol>
        )}
      </Show>
    </Show>
  );
}
