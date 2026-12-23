/** The branch and pull request a ticket is worked on in, with the commit the branch is at now. */
import { onCleanup, Show } from "solid-js";
import { call, type Work } from "./api";
import { live } from "./live";
import { attempt, say } from "./shared";

const PROBLEM: Record<string, string> = {
  branch_missing: "This branch is gone. It may have been merged, renamed or deleted.",
  repo_missing: "The repository is no longer there, so its commit is unknown.",
  unresolved: "The commit cannot be read from this repository.",
};

/** `nicodes/lalia #12` for the usual addresses, otherwise the address itself. */
function short(address: string) {
  const [, repo, number] = /^https?:\/\/[^/]+\/(.+?)\/(?:-\/)?(?:pull|pulls|merge_requests)\/(\d+)\b/.exec(address) ?? [];
  return repo ? `${repo} #${number}` : address.replace(/^https?:\/\//, "");
}

export function WorkFacts(props: { ticket: number }) {
  const work = live(() => props.ticket, (id) => call<Work>("ticket.work", { id }), (c) => (c.type === "ticket" && c.id === props.ticket) || c.type === "redacted");
  // A commit sends no event, so look again while somebody is looking.
  const looking = setInterval(() => document.visibilityState === "visible" && void work.refresh(), 5000);
  onCleanup(() => clearInterval(looking));
  const copy = (commit: string) => attempt(async () => { await navigator.clipboard.writeText(commit); say("Copied the whole commit hash."); });

  return (
    <Show when={work.value()?.branch || work.value()?.pr}>
      <dt>Branch or PR</dt>
      <dd class="work">
        <Show when={work.value()!.branch}>
          {(branch) => (
            <>
              <code title={work.value()!.repo ?? undefined}>{branch()}</code>
              {/* What could not be checked just now is not shown as current. */}
              <Show when={!work.error()} fallback={<small>The commit cannot be checked right now.</small>}>
                <Show when={work.value()!.state === "current" && work.value()!.commit} fallback={<small classList={{ problem: work.value()!.state !== "branch_missing" }}>{PROBLEM[work.value()!.state ?? ""] ?? PROBLEM.unresolved}</small>}>
                  {(commit) => <small>now at <button class="link commit" title={`Copy ${commit()}`} onClick={() => copy(commit())}>{commit().slice(0, 10)}</button></small>}
                </Show>
              </Show>
            </>
          )}
        </Show>
        <Show when={work.value()!.pr}>{(pr) => <a class="pr" href={pr()} target="_blank" rel="noopener noreferrer">{short(pr())}</a>}</Show>
      </dd>
    </Show>
  );
}
