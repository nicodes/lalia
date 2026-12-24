/** Who works on a ticket and who reviews it. */
import { For, Show } from "solid-js";
import type { Ticket } from "./api";
import { agentDetails, Avatar, PersonName, stateOf, useSession } from "./shared";

/** More than this many are a number, so that a card keeps its size. */
const SHOWN = 2;

/** The agents of a ticket in the room of a card: overlapping, and outlined if they review. */
function Stack(props: { names: string[]; what: "Assigned to" | "Reviewed by"; named?: boolean }) {
  const { users } = useSession();
  // One more avatar takes the room of the number "1".
  const shown = () => props.names.slice(0, props.names.length === SHOWN + 1 ? SHOWN + 1 : SHOWN);
  const said = () => `${props.what} ${props.names.map((name) => {
    const user = users().find((u) => u.username === name);
    return user ? [name, ...agentDetails(user), `(${stateOf(user)})`].join(" ") : name;
  }).join(", ")}`;
  return (
    <Show when={props.names.length}>
      <span class="crew" classList={{ reviewers: props.what === "Reviewed by" }}>
        <span class="avatar-stack" role="img" aria-label={said()} title={said()}>
          <For each={shown()}>{(name) => <Avatar name={name} />}</For>
          <Show when={props.names.length > shown().length}><span class="rest">+{props.names.length - shown().length}</span></Show>
        </span>
        <Show when={props.named && props.names.length === 1}><PersonName name={props.names[0]} /></Show>
      </span>
    </Show>
  );
}

/** Name a single assignee. Larger groups and reviewers use stacks. */
export const Crews = (props: { ticket: Ticket }) => (
  <Show when={props.ticket.assignees.length || props.ticket.reviewers.length}>
    <span class="crews"><Stack what="Assigned to" named names={props.ticket.assignees} /><Stack what="Reviewed by" names={props.ticket.reviewers} /></span>
  </Show>
);

export const People = (props: { names: string[] }) => (
  <ul class="crew-list"><For each={props.names}>{(name) => <li><PersonName name={name} avatar /></li>}</For></ul>
);
