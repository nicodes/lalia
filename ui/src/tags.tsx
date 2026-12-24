/** Tags: free text that people put on tickets to find them again. */
import { useSearchParams } from "@solidjs/router";
import { createMemo, createSignal, createUniqueId, For, Show } from "solid-js";
import { all, type Tag, type TicketStatusFilter } from "./api";
import { live } from "./live";

/** What the daemon would store. A space becomes a hyphen, so that nobody has to know the rule. */
const tidy = (text: string) => text.trim().toLowerCase().replace(/\s+/g, "-");

/** Tags in use, on one board or all, the most used first. */
export const allTags = (board?: () => string | undefined, status?: () => TicketStatusFilter | undefined) =>
  live(() => ({ board: board?.() || null, status: status?.() ?? "all" }),
    async (args) => (await all<Tag>("tag.list", args)).sort((a, b) => b.ticket_count - a.ticket_count),
    (c) => ["ticket", "board", "redacted"].includes(c.type));

/** The tags in the address, so that a filtered view can be linked to and gone back to. */
export function useTagFilter() {
  const [params, setParams] = useSearchParams<{ tags?: string | string[] }>();
  // People write addresses by hand too, so accept `?tags=UI&tags=bug` as well.
  const chosen = createMemo(() => [...new Set([params.tags ?? []].flat().join(",").split(",").map(tidy).filter(Boolean))]);
  const choose = (tags: string[]) => setParams({ tags: tags.join(",") || undefined });
  const toggle = (tag: string) => choose(chosen().includes(tag) ? chosen().filter((t) => t !== tag) : [...chosen(), tag]);
  return { chosen, choose, toggle };
}

/** Chosen tags, and a field to add one from those in use. What was typed comes last: only archived tickets may have it, and those are not counted as in use. */
export function TagField(props: { label: string; chosen: string[]; board?: string; status?: TicketStatusFilter; onChange: (tags: string[]) => unknown }) {
  const id = createUniqueId();
  const known = allTags(() => props.board, () => props.status);
  const [text, setText] = createSignal("");
  const [open, setOpen] = createSignal(false);
  const [choice, setChoice] = createSignal(0);
  let input!: HTMLInputElement;

  const options = () => {
    const typed = tidy(text());
    const free = (known.value() ?? []).filter((t) => !props.chosen.includes(t.tag));
    const found = free.filter((t) => t.tag.includes(typed)).sort((a, b) => Number(b.tag === typed) - Number(a.tag === typed) || Number(b.tag.startsWith(typed)) - Number(a.tag.startsWith(typed))).slice(0, 7);
    const fresh = typed && !props.chosen.includes(typed) && !free.some((t) => t.tag === typed) ? [{ tag: typed, ticket_count: 0 }] : [];
    return [...found, ...fresh];
  };
  const shown = () => (open() ? options() : []);
  const write = (value: string) => { input.value = value; setText(value); setChoice(0); };
  const add = (tag: string) => {
    write("");
    setOpen(false);
    if (tag && !props.chosen.includes(tag)) void props.onChange([...props.chosen, tag]);
  };
  const remove = (tag: string) => {
    void props.onChange(props.chosen.filter((t) => t !== tag));
    input.focus();
  };
  const keys = (e: KeyboardEvent) => {
    if (e.isComposing) return;
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (step && options().length) {
      if (shown().length) setChoice((c) => (c + step + shown().length) % shown().length);
      setOpen(true);
    } else if (e.key === "Enter" && (text().trim() || (shown().length && choice()))) {
      const picked = shown()[choice()];
      if (picked) add(picked.tag);
    } else if (e.key === "," && text().trim()) {
      add(tidy(text()));
    } else if (e.key === "Escape" && (text() || shown().length)) {
      write("");
      setOpen(false);
    } else if (e.key === "Backspace" && !text() && props.chosen.length) remove(props.chosen.at(-1)!);
    else return;
    e.preventDefault();
    e.stopPropagation();
  };

  return (
    <div class="tag-field" onClick={(e) => e.target === e.currentTarget && input.focus()}>
      <For each={props.chosen}>
        {(tag) => <span class="tag">{tag}<button type="button" aria-label={`Remove ${tag}`} onClick={() => remove(tag)}>✕</button></span>}
      </For>
      <input ref={input} aria-label={props.label} placeholder={props.label} maxLength={40} autocomplete="off" autocapitalize="none" spellcheck={false}
        role="combobox" aria-expanded={shown().length > 0} aria-controls={id} aria-activedescendant={shown().length ? `${id}-${choice()}` : undefined}
        onClick={() => setOpen(true)} onInput={(e) => { setText(e.currentTarget.value); setChoice(0); setOpen(true); }} onKeyDown={keys}
        onBlur={() => setOpen(false)} />
      <Show when={shown().length}>
        <ul class="suggestions" role="listbox" id={id} aria-label="Tags">
          <For each={shown()}>
            {(t, i) => (
              <li role="option" id={`${id}-${i()}`} aria-selected={i() === choice()} onMouseDown={(e) => { e.preventDefault(); add(t.tag); }}>
                <span class="tag">{t.tag}</span> <small>{t.ticket_count ? `${t.ticket_count} ${t.ticket_count === 1 ? "ticket" : "tickets"}` : "not in use now"}</small>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </div>
  );
}
