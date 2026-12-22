/** Notices that the daemon now serves a different web app than the one this page runs. */
import { createSignal, Show } from "solid-js";
import { onChange } from "./live";

/** The files a page is built from. Their names carry a hash, so they say which build it is. */
const build = (page: Document) => [...page.querySelectorAll('script[src^="/assets/"], link[rel=stylesheet][href^="/assets/"]')].map((e) => e.getAttribute("src") ?? e.getAttribute("href")).sort().join();
const mine = build(document);

/** Something written or cleared here that a refresh would lose. What is typed in a search box is no loss. */
const unsent = () => [...document.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>("textarea, input:not([type=search])")].some((e) => e.value !== e.defaultValue.replace(/\r\n?/g, "\n"));

/** Only ever offers: the page may hold a draft, so when to refresh is up to whoever is using it. */
export function UpgradeNotice() {
  const [outdated, setOutdated] = createSignal(false);
  // An upgrade restarts the daemon, and every page then connects again.
  onChange(async (change) => {
    if (change.type !== "hello") return;
    const response = await fetch("/", { cache: "no-store" }).catch(() => undefined);
    if (!response?.ok) return;
    const served = build(new DOMParser().parseFromString(await response.text().catch(() => ""), "text/html"));
    if (served) setOutdated(served !== mine);
  });
  const refresh = () => {
    if (!unsent() || confirm("Refresh now? What you have written here but not sent will be lost.")) location.reload();
  };
  return (
    <div role="status">
      <Show when={outdated()}>
        <div class="upgraded">
          <p><strong>Lalia was upgraded.</strong> Refresh to get the new version.</p>
          <button onClick={refresh}>Refresh</button>
          <button class="link" onClick={() => setOutdated(false)}>Not now</button>
        </div>
      </Show>
    </div>
  );
}
