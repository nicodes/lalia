/** Notices that the daemon now serves a different web app than the one this page runs. */
import { createSignal, Show } from "solid-js";
import { onChange } from "./live";

/** The files a page is built from. Their names carry a hash, so they say which build it is. */
const build = (page: Document) => [...page.querySelectorAll('script[src^="/assets/"], link[rel=stylesheet][href^="/assets/"]')].map((e) => e.getAttribute("src") ?? e.getAttribute("href")).sort().join();
const mine = build(document);

/** Only ever offers: when to lose their place is up to whoever is reading. */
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
  return (
    <div role="status">
      <Show when={outdated()}>
        <div class="upgraded">
          <p><strong>Lalia was upgraded.</strong> Refresh to get the new version.</p>
          <button onClick={() => location.reload()}>Refresh</button>
          <button class="link" onClick={() => setOutdated(false)}>Not now</button>
        </div>
      </Show>
    </div>
  );
}
