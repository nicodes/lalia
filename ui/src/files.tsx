/** Files that agents attach. They are untrusted: only plain images are shown, everything else is saved. */
import { createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { ApiError, call, content, type Attachment } from "./api";
import { onChange } from "./live";
import { plainName } from "./names";
import { attempt, Dialog, Menu, useSession } from "./shared";

/** What a browser can show without running anything in it. SVG and HTML are not among them. */
const IMAGES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"]);
export const isImage = (file: Attachment) => IMAGES.has(file.type);

export const size = (bytes: number) => (bytes < 1024 ? `${bytes} ${bytes === 1 ? "byte" : "bytes"}` : bytes < 1048576 ? `${Math.round(bytes / 1024)} KB` : `${(bytes / 1048576).toFixed(1)} MB`);

/** The type comes from our own list and never from the file, so the browser cannot be talked into another one. */
const address = async (file: Attachment, type: string, options?: Parameters<typeof content>[1]) => URL.createObjectURL(new Blob([await content(file.id, options)], { type }));

const save = (file: Attachment) => attempt(async () => {
  const href = await address(file, "application/octet-stream", { first: true });
  Object.assign(document.createElement("a"), { href, download: plainName(file.name) }).click();
  setTimeout(() => URL.revokeObjectURL(href), 60_000);
});

export function Files(props: { files?: Attachment[] }) {
  const { me } = useSession();
  const mayRedact = () => me().kind === "human" && me().admin;
  const redact = (file: Attachment) => confirm(`Erase the file ${plainName(file.name)} for good? Every other copy of the same file goes too. The post stays and shows that a file was redacted.`) && attempt(() => call("admin.redact", { kind: "file", id: file.id }));
  const kept = () => (props.files ?? []).filter((f) => !f.redacted_at);
  const images = () => kept().filter(isImage);
  const [open, setOpen] = createSignal<number>();
  /** Gone as soon as the file is redacted, also from another place. */
  const opened = () => images().find((f) => f.id === open());

  return (
    <Show when={props.files?.length}>
      <Show when={images().length}>
        <ul class="pictures" classList={{ single: images().length === 1 }}><For each={images()}>{(f) => <li><Picture file={f} onOpen={() => setOpen(f.id)} /></li>}</For></ul>
      </Show>
      <ul class="files">
        <For each={props.files!.filter((f) => f.redacted_at || !isImage(f))}>
          {(f) => (
            <li>
              <Show when={!f.redacted_at} fallback={<span class="gone">A file was redacted.</span>}>
                <button class="file" onClick={() => save(f)} title={`Save ${plainName(f.name)}`}><Sheet /><span class="file-name">{plainName(f.name)}</span><small>{size(f.size)}</small></button>
                <Show when={mayRedact()}><Menu label="More actions"><button class="danger" onClick={() => redact(f)}>Redact</button></Menu></Show>
              </Show>
            </li>
          )}
        </For>
      </ul>
      <Show when={opened()}>
        {(f) => (
          <Dialog title={plainName(f().name)} onClose={() => setOpen(undefined)} picture>
            <Large file={f()} />
            <div class="row picture-actions">
              <small>{size(f().size)}</small><span class="spacer" />
              <Show when={mayRedact()}><button class="danger" onClick={async () => { if (await redact(f())) setOpen(undefined); }}>Redact</button></Show>
              <button onClick={() => save(f())}>Save</button>
            </div>
          </Dialog>
        )}
      </Show>
    </Show>
  );
}

const Sheet = () => <svg class="glyph" viewBox="0 0 16 16" aria-hidden="true"><path d="M3.5 1.8h6l3 3v9.4h-9ZM9.5 1.8v3h3" /></svg>;

/** The picture of a file, for as long as it is on the page. */
function useImage(file: () => Attachment, first = false) {
  const [src, setSrc] = createSignal<string>();
  const [failed, setFailed] = createSignal(false);
  const over = new AbortController();
  let lost = false;
  const load = async () => {
    lost = false;
    try {
      const made = await address(file(), file().type, { first, signal: over.signal });
      if (over.signal.aborted) return URL.revokeObjectURL(made);
      setSrc(made);
      setFailed(false);
    } catch (e) {
      lost = e instanceof ApiError && e.code === "CONNECTION_FAILED";
      setFailed(true);
    }
  };
  // The connection is back.
  onChange((change) => change.type === "hello" && lost && void load());
  onCleanup(() => { over.abort(); if (src()) URL.revokeObjectURL(src()!); });
  return { src, failed, load, fail: () => setFailed(true) };
}

/** A preview of a fixed size, so that nothing moves when it arrives. It is fetched when it comes near. */
function Picture(props: { file: Attachment; onOpen: () => void }) {
  const image = useImage(() => props.file);
  let button!: HTMLButtonElement;
  onMount(() => {
    const near = new IntersectionObserver((seen) => { if (seen.some((s) => s.isIntersecting)) { near.disconnect(); void image.load(); } }, { rootMargin: "400px" });
    near.observe(button);
    onCleanup(() => near.disconnect());
  });
  return (
    <button class="picture" ref={button} onClick={props.onOpen} title={`${plainName(props.file.name)}, ${size(props.file.size)}`} aria-label={`Open the image ${plainName(props.file.name)}`}>
      <Show when={!image.failed()} fallback={<small>This image did not load</small>}><Show when={image.src()}>{(src) => <img src={src()} alt="" onError={image.fail} />}</Show></Show>
    </button>
  );
}

/** Fitted to the window. One that gets too small that way can take the whole width and scroll; a long page starts like that. */
function Large(props: { file: Attachment }) {
  const image = useImage(() => props.file, true);
  const [grows, setGrows] = createSignal(false);
  const [full, setFull] = createSignal(false);
  void image.load();
  const measure = (img: HTMLImageElement) => {
    const { naturalWidth: width, naturalHeight: height } = img;
    // The widest that the dialog can get.
    setGrows(Math.min(width, innerWidth - 75, 1200) > img.clientWidth * 1.25);
    setFull(grows() && height > width * 2.5);
  };
  const picture = (src: string) => <img src={src} alt={plainName(props.file.name)} onLoad={(e) => measure(e.currentTarget)} onError={image.fail} />;
  return (
    <div class="opened" classList={{ full: full() }}>
      <Show when={!image.failed()} fallback={<p class="gone">This image did not load. You can still save it.</p>}>
        <Show when={image.src()}>
          {(src) => <button class="zoom" disabled={!grows()} aria-pressed={full()} aria-label="Full width" onClick={() => setFull(!full())}>{picture(src())}</button>}
        </Show>
      </Show>
    </div>
  );
}
