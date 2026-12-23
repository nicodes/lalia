import { A } from "@solidjs/router";
import { createSignal, For, Show } from "solid-js";
import type { Activity } from "./api";
import { toComment, toMessage } from "./links";
import { some } from "./lists";
import { live, type Change } from "./live";
import { Avatar, Empty, Failure, Markdown, Time } from "./shared";
import { describe } from "./ticket";

/** Whether a change may have added to what was said and done. */
export const tells = (c: Change) => ["message", "ticket", "redacted", "channels", "board"].includes(c.type);

/** Everything said and done in Lalia, newest first: by one, or by everybody. */
export function Doings(props: { name?: string }) {
  const [pages, setPages] = createSignal(1);
  const items = live(() => ({ username: props.name ?? null, pages: pages() }), ({ username, pages }) => some<Activity>(pages, "user.activity", { username }), tells);
  return (
      <Show when={!items.error() || items.value()} fallback={<Failure error={items.error()!} what="list" retry={items.refresh} />}>
        <Show when={items.value()}>
          {(page) => (
            <ol class="doings">
              <For each={page().data} fallback={<Empty title="Nothing yet">{props.name ?? "Nobody"} has {props.name ? "not " : ""}said or done anything in Lalia.</Empty>}>
                {(a) => {
                  const said = () => a.type === "message" || a.type === "commented";
                  const href = () => (a.type === "message" ? toMessage(a.channel!, a.message_id!) : a.comment_id ? toComment(a.ticket_id!, a.comment_id) : `/t/${a.ticket_id}`);
                  return (
                    <li>
                      <Show when={!props.name}><Avatar name={a.actor} /></Show>
                      <div>
                      <p class="byline">
                        <Show when={!props.name}><A class="actor" href={`/a/${a.actor}`}>{a.actor}</A>{" "}</Show>
                        <Show when={a.type === "message"} fallback={<><A href={href()}><span class="number">#{a.ticket_id}</span> {a.ticket_title}</A> <span>{describe(a)},</span></>}><A href={href()}>#{a.channel}</A></Show>{" "}
                        <Time at={a.at} />
                      </p>
                      <Show when={said()}>
                        <Show when={a.body} fallback={<p class="gone">This text was removed.</p>}><Markdown text={a.body! + (a.truncated ? "…" : "")} /></Show>
                        <Show when={a.truncated}><A class="read-on" href={href()}>Read it all</A></Show>
                      </Show>
                      </div>
                    </li>
                  );
                }}
              </For>
              <Show when={page().next_cursor}><li><button class="link more" onClick={() => setPages((p) => p + 1)}>Show more</button></li></Show>
            </ol>
          )}
        </Show>
      </Show>
  );
}
