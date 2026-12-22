import MarkdownIt from "markdown-it";

/** `@name` and `#42`, by the same rules the daemon uses to decide who is notified. */
const REFERENCE = /(?<![\w@.+/-])(?:@([a-z0-9](?:[a-z0-9_-]{0,30}[a-z0-9])?)(?=[_-]*(?![\w@-]|\/\w))|#(\d{1,12})(?!\w))/gi;

interface Env { users?: Set<string>; me: string }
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
        if (name && !users.has(name)) continue;
        parts.push(text(token.content.slice(end, match.index)));
        parts.push(Object.assign(new state.Token(name ? "mention" : "ticket", "", 0), { content: name ?? match[2] }));
        end = match.index + match[0].length;
      }
      return [...parts, text(token.content.slice(end))];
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
  tokens[i]!.attrSet("target", "_blank");
  tokens[i]!.attrSet("rel", "noopener noreferrer");
  return self.renderToken(tokens, i, options);
};

export const render = (source: string, users: Set<string>, me: string) => md.render(source, { users, me } satisfies Env);

/** Text from outside Lalia, where `#42` and `@name` may mean something else. */
export const renderPlain = (source: string) => md.render(source, { me: "" } satisfies Env);

/** Handles in a draft, for the hint under the composer. The daemon has the last word. */
export function mentions(source: string): string[] {
  const found = new Set<string>();
  for (const block of md.parse(source, { users: new Set(), me: "" })) {
    for (const token of block.children ?? []) {
      if (token.type !== "text") continue;
      for (const match of token.content.matchAll(REFERENCE)) if (match[1]) found.add(match[1].toLowerCase());
    }
  }
  return [...found];
}
