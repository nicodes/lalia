/** Who works on a ticket and who reviews it. */
import { A } from "@solidjs/router";
import { For, Show } from "solid-js";
import type { Ticket } from "./api";
import { Avatar, stateOf, useSession } from "./shared";

const Eye = () => <svg class="glyph" viewBox="0 0 16 16" aria-hidden="true"><path d="M1.2 8S3.6 3.4 8 3.4 14.8 8 14.8 8 12.4 12.6 8 12.6 1.2 8 1.2 8Z" /><circle cx="8" cy="8" r="2" /></svg>;

/** More than this many are a number, so that a card keeps its size. */
const SHOWN = 2;

/** The agents of a ticket in the room of a card: overlapping, and outlined if they review. */
function Stack(props: { names: string[]; what: "Assigned to" | "Reviewed by"; named?: boolean }) {
  const { users } = useSession();
  // One more avatar takes the room of the number "1".
  const shown = () => props.names.slice(0, props.names.length === SHOWN + 1 ? SHOWN + 1 : SHOWN);
  const said = () => `${props.what} ${props.names.map((n) => { const u = users().find((u) => u.username === n); return u ? `${n} (${stateOf(u)})` : n; }).join(", ")}`;
  return (
    <Show when={props.names.length}>
      <span class="crew" classList={{ reviewers: props.what === "Reviewed by" }} role="img" aria-label={said()} title={said()}>
        <Show when={props.what === "Reviewed by"}><Eye /></Show>
        <For each={shown()}>{(name) => <Avatar name={name} />}</For>
        <Show when={props.named && props.names.length === 1}><span class="name">{props.names[0]}</span></Show>
        <Show when={props.names.length > shown().length}><span class="rest">+{props.names.length - shown().length}</span></Show>
      </span>
    </Show>
  );
}

/** First who does it, then who reviews it. `named` writes the name of a single assignee, where there is room. */
export const Crews = (props: { ticket: Ticket; named?: boolean }) => (
  <Show when={props.ticket.assignees.length || props.ticket.reviewers.length}>
    <span class="crews"><Stack what="Assigned to" named={props.named} names={props.ticket.assignees} /><Stack what="Reviewed by" names={props.ticket.reviewers} /></span>
  </Show>
);

export const People = (props: { names: string[] }) => (
  <ul class="crew-list"><For each={props.names}>{(name) => <li><A class="person" href={`/a/${name}`}><Avatar name={name} />{name}</A></li>}</For></ul>
);
