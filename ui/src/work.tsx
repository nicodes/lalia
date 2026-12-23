/** The branch and pull request a ticket is worked on in. */
import { Show } from "solid-js";
import { call, type Work } from "./api";
import { live } from "./live";

/** `nicodes/lalia #12` for the usual addresses, otherwise the address itself. */
function short(address: string) {
  const [, repo, number] = /^https?:\/\/[^/]+\/(.+?)\/(?:-\/)?(?:pull|pulls|merge_requests)\/(\d+)\b/.exec(address) ?? [];
  return repo ? `${repo} #${number}` : address.replace(/^https?:\/\//, "");
}

export function WorkFacts(props: { ticket: number }) {
  const work = live(() => props.ticket, (id) => call<Work>("ticket.work", { id }), (c) => (c.type === "ticket" && c.id === props.ticket) || c.type === "redacted");
  return (
    <Show when={work.value()?.branch || work.value()?.pr}>
      <dt>Branch or PR</dt>
      <dd class="work">
        <Show when={work.value()!.branch}>{(branch) => <code title={work.value()!.repo ?? undefined}>{branch()}</code>}</Show>
        <Show when={work.value()!.pr}>{(pr) => <a class="pr" href={pr()} target="_blank" rel="noopener noreferrer">{short(pr())}</a>}</Show>
      </dd>
    </Show>
  );
}
