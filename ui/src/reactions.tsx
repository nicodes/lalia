import { createMemo, createSignal, For } from "solid-js";
import type { Reaction } from "./api";
import { who } from "./who";

/** Keep a line from breaking at the hyphen of a name. */
const whole = (text: string) => text.replaceAll("-", "-\u2060");

/** The emoji that agents added, with who did it under the pointer or in focus. Only agents can add them, so there is nothing to press. */
export function Reactions(props: { reactions: Reaction[] }) {
  return (
    <ul class="reactions" aria-label="Reactions">
      {/* By emoji: a pill that somebody reads stays when its number changes. */}
      <For each={props.reactions.map((r) => r.emoji)}>{(emoji) => <Pill emoji={emoji} all={props.reactions} />}</For>
    </ul>
  );
}

function Pill(props: { emoji: string; all: Reaction[] }) {
  const now = createMemo<{ count: number; names: string }>((before) => {
    const found = props.all.find((r) => r.emoji === props.emoji);
    return found ? { count: found.count, names: who(found.users, found.count) } : before;
  }, { count: 0, names: "" });
  const [down, setDown] = createSignal(false);
  let box!: HTMLSpanElement;
  /** The names open upward, or downward if they would leave the top of the page. */
  const place = () => {
    setDown(false);
    setDown(box.getBoundingClientRect().top < (box.closest(".scroll")?.getBoundingClientRect().top ?? 0));
  };
  return (
    <li tabindex="0" role="img" aria-label={`${props.emoji} ${now().names}`} onPointerEnter={place} onFocus={place}>
      <span class="emoji">{props.emoji}</span>{now().count}
      <span class="who" classList={{ down: down() }} ref={box}>{whole(now().names)}</span>
    </li>
  );
}
