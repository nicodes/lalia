/** The branch and the pull requests a ticket is worked on in. */
import { Show } from "solid-js";
import { call, type Work } from "./api";
import { live } from "./live";
import { shorts } from "./address";
import { Few } from "./shared";

export const PullRequests = (props: { all: string[] }) => (
  <Show when={props.all.length}>
    <dt>{props.all.length === 1 ? "Pull request" : "Pull requests"}</dt>
    <dd><div class="prs"><Few all={props.all}>{(address) => <a class="pr" href={address} title={address} target="_blank" rel="noopener noreferrer">{shorts(props.all)[props.all.indexOf(address)]}</a>}</Few></div></dd>
  </Show>
);

export function Branch(props: { ticket: number }) {
  const work = live(() => props.ticket, (id) => call<Work>("ticket.work", { id }), (c) => (c.type === "ticket" && c.id === props.ticket) || c.type === "redacted");
  return <Show when={work.value()?.branch}>{(branch) => <><dt>Branch</dt><dd class="work"><code title={work.value()!.repo ?? undefined}>{branch()}</code></dd></>}</Show>;
}
