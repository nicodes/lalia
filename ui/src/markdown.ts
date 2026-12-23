import MarkdownIt from "markdown-it";
import { inside } from "./links";

/** `@name`, `@here` and `#42`, by the same rules the daemon uses to decide who is notified. */
const REFERENCE = /(?<![\w@.+/-])(?:@([a-z0-9](?:[a-z0-9_-]{0,30}[a-z0-9])?)(?=[_-]*(?![\w@-]|\/\w))|#(\d{1,12})(?!\w))/gi;

interface Env { users?: Set<string>; me: string; origin: string }
const of = (env: unknown) => env as Env;

// `html: false` escapes all markup in the source, and markdown-it refuses javascript: links.
const md = new MarkdownIt({ html: false, linkify: true, breaks: true });
md.linkify.set({ fuzzyLink: false, fuzzyEmail: false });

md.core.ruler.push("references", (state) => {
  const { users } = of(state.env);
  if (!users) return;
  for (const block of state.tokens) {
    if (block.type !== "inline" || !block.children) continue;
    let inLink = 0;
    block.children = block.children.flatMap((token) => {
      if (token.type === "link_open") inLink++;
      if (token.type === "link_close") inLink--;
      if (token.type !== "text" || inLink) return [token];
      const parts = [];
      let end = 0;
      const text = (content: string) => Object.assign(new state.Token("text", "", 0), { content });
      for (const match of token.content.matchAll(REFERENCE)) {
        const name = match[1]?.toLowerCase();
        if (name && name !== "here" && !users.has(name)) continue;
        parts.push(text(token.content.slice(end, match.index)));
        parts.push(Object.assign(new state.Token(name ? "mention" : "ticket", "", 0), { content: name ?? match[2] }));
        end = match.index + match[0].length;
      }
      return [...parts, text(token.content.slice(end))];
    });
  }
});

// A link to something in Lalia opens here, and has a short name if it was written as a bare address.
md.core.ruler.push("inside", (state) => {
  for (const block of state.tokens) {
    block.children?.forEach((token, i, all) => {
      if (token.type !== "link_open") return;
      const found = inside(String(token.attrGet("href") ?? ""), of(state.env).origin);
      if (!found) return;
      token.attrSet("href", found.path);
      token.meta = { inside: true };
      if (token.info !== "auto" || !found.label) return;
      token.attrSet("class", "ticket-ref");
      all[i + 1]!.content = found.label;
    });
  }
});

const escape = md.utils.escapeHtml;
md.renderer.rules.mention = (tokens, i, _options, env) => {
  const name = tokens[i]!.content;
  return `<span class="mention${name === of(env).me ? " mention-me" : ""}">@${escape(name)}</span>`;
};
md.renderer.rules.ticket = (tokens, i) => `<a class="ticket-ref" href="/t/${tokens[i]!.content}">#${tokens[i]!.content}</a>`;
// Remote images would tell their server who is reading, so they become plain links.
md.renderer.rules.image = (tokens, i) => {
  const src = String(tokens[i]!.attrGet("src") ?? "");
  return `<a href="${escape(src)}" target="_blank" rel="noopener noreferrer">${escape(tokens[i]!.content || src)}</a>`;
};
md.renderer.rules.link_open = (tokens, i, options, _env, self) => {
  if (!tokens[i]!.meta?.inside) {
    tokens[i]!.attrSet("target", "_blank");
    tokens[i]!.attrSet("rel", "noopener noreferrer");
  }
  return self.renderToken(tokens, i, options);
};

const here = globalThis.location?.origin ?? "";
export const render = (source: string, users: Set<string>, me: string, origin = here) => md.render(source, { users, me, origin } satisfies Env);

/** Text from outside Lalia, where `#42` and `@name` may mean something else. */
export const renderPlain = (source: string) => md.render(source, { me: "", origin: here } satisfies Env);
