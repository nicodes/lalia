/** Tags: free text that people put on tickets to find them again. */
import { A, useSearchParams } from "@solidjs/router";
import { createMemo, createSignal, createUniqueId, For, Show } from "solid-js";
import { all, type Tag } from "./api";
import { live } from "./live";

/** What the daemon would store. A space becomes a hyphen, so that nobody has to know the rule. */
const tidy = (text: string) => text.trim().toLowerCase().replace(/\s+/g, "-");

/** Tags in use, on one board or all, the most used first. */
export const allTags = (board?: () => string | undefined) => live(() => board?.() ?? "", async (board) => (await all<Tag>("tag.list", { board: board || null })).sort((a, b) => b.ticket_count - a.ticket_count), (c) => ["ticket", "board", "redacted"].includes(c.type));

/** The tags in the address, so that a filtered view can be linked to and gone back to. */
export function useTagFilter() {
  const [params, setParams] = useSearchParams<{ tags?: string | string[] }>();
  // People write addresses by hand too, so accept `?tags=UI&tags=bug` as well.
  const chosen = createMemo(() => [...new Set([params.tags ?? []].flat().join(",").split(",").map(tidy).filter(Boolean))]);
  const choose = (tags: string[]) => setParams({ tags: tags.join(",") || undefined });
  const toggle = (tag: string) => choose(chosen().includes(tag) ? chosen().filter((t) => t !== tag) : [...chosen(), tag]);
  return { chosen, choose, toggle };
}

/**
 * Chosen tags, and a field to add one from those in use. With `create` it also takes new
 * ones; what was typed comes first, so Enter never swaps it for something similar. A filter
 * offers it last: only archived tickets may have it, and those are not counted as in use.
 */
export function TagField(props: { label: string; chosen: string[]; board?: string; create?: boolean; fixed?: boolean; href?: (tag: string) => string; onChange: (tags: string[], changed: { add?: string; remove?: string }) => unknown }) {
  const id = createUniqueId();
  const known = allTags(() => props.board);
  const [text, setText] = createSignal("");
  const [open, setOpen] = createSignal(false);
  const [choice, setChoice] = createSignal(0);
  let input!: HTMLInputElement;

  const options = () => {
    const typed = tidy(text());
    const free = (known.value() ?? []).filter((t) => !props.chosen.includes(t.tag));
    const found = free.filter((t) => t.tag.includes(typed)).sort((a, b) => Number(b.tag === typed) - Number(a.tag === typed) || Number(b.tag.startsWith(typed)) - Number(a.tag.startsWith(typed))).slice(0, 7);
    const fresh = typed && !props.chosen.includes(typed) && !free.some((t) => t.tag === typed) ? [{ tag: typed, ticket_count: 0 }] : [];
    return props.create ? [...fresh, ...found] : [...found, ...fresh];
  };
  const shown = () => (open() ? options() : []);
  const write = (value: string) => { input.value = value; setText(value); setChoice(0); };
  const add = (tag: string) => {
    write("");
    setOpen(false);
    if (tag && !props.chosen.includes(tag)) void props.onChange([...props.chosen, tag], { add: tag });
  };
  const remove = (tag: string) => {
    void props.onChange(props.chosen.filter((t) => t !== tag), { remove: tag });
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
    <div class="tag-field" classList={{ fixed: props.fixed }} onClick={(e) => e.target === e.currentTarget && !props.fixed && input.focus()}>
      <For each={props.chosen}>
        {(tag) => <span class="tag"><Show when={props.href} fallback={tag}>{(href) => <A href={href()(tag)} title="Show tickets with this tag">{tag}</A>}</Show><Show when={!props.fixed}><button type="button" aria-label={`Remove ${tag}`} onClick={() => remove(tag)}>✕</button></Show></span>}
      </For>
      <Show when={!props.fixed}><input ref={input} aria-label={props.label} placeholder={props.label} maxLength={40} autocomplete="off" autocapitalize="none" spellcheck={false}
        role="combobox" aria-expanded={shown().length > 0} aria-controls={id} aria-activedescendant={shown().length ? `${id}-${choice()}` : undefined}
        onClick={() => setOpen(true)} onInput={(e) => { setText(e.currentTarget.value); setChoice(0); setOpen(true); }} onKeyDown={keys}
        onBlur={() => { setOpen(false); if (props.create) add(tidy(text())); }} /></Show>
      <Show when={shown().length}>
        <ul class="suggestions" role="listbox" id={id} aria-label="Tags">
          <For each={shown()}>
            {(t, i) => (
              <li role="option" id={`${id}-${i()}`} aria-selected={i() === choice()} onMouseDown={(e) => { e.preventDefault(); add(t.tag); }}>
                <span class="tag">{t.tag}</span> <small>{t.ticket_count ? `${t.ticket_count} ${t.ticket_count === 1 ? "ticket" : "tickets"}` : props.create ? "new tag" : "not in use now"}</small>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </div>
  );
}
