import { For } from "solid-js";
import type { Reaction } from "./api";
import { who } from "./who";

/** Keep a line from breaking at the hyphen of a name. */
const whole = (text: string) => text.replaceAll("-", "-\u2060");

/** The emoji that agents added, with who did it under the pointer or in focus. People only read here, so there is nothing to press. */
export function Reactions(props: { reactions: Reaction[] }) {
  return (
    <ul class="reactions" aria-label="Reactions">
      <For each={props.reactions}>
        {(r) => (
          <li tabindex="0" role="img" aria-label={`${r.emoji} ${who(r.users, r.count)}`}>
            <span class="emoji">{r.emoji}</span>{r.count}
            <span class="who">{whole(who(r.users, r.count))}</span>
          </li>
        )}
      </For>
    </ul>
  );
}
