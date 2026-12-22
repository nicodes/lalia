import { expect, test } from "bun:test";
import { mentions, render } from "./markdown";

const show = (source: string) => render(source, new Set(["hermes", "a_b"]), "hermes");

test("nothing in a message can become markup or script", () => {
  for (const source of [
    "<script>alert(1)</script>",
    "<img src=x onerror=alert(1)>",
    "[x](javascript:alert(1))",
    "[x](JaVaScRiPt&#58;alert(1))",
    "[x](data:text/html,<script>alert(1)</script>)",
    '![x](https://e.example/a.png" onerror="alert(1))',
    '![" onmouseover="alert(1)](https://e.example/a.png)',
    "<svg/onload=alert(1)>\n\n<iframe src=javascript:alert(1)>",
    "```\"><script>alert(1)</script>\nx\n```",
    '@hermes"><img src=x onerror=alert(1)>',
  ]) {
    const html = show(source);
    const tags = [...html.matchAll(/<\/?([a-z0-9]+)([^>]*)>/gi)];
    for (const [, name, attributes] of tags) {
      expect(["p", "a", "span", "pre", "code", "br"]).toContain(name!.toLowerCase());
      expect(attributes!.replace(/"[^"]*"/g, "")).not.toMatch(/\son\w+=/i);
      expect(attributes!).not.toMatch(/href="\s*(javascript|data):/i);
    }
  }
});

test("mentions and ticket references follow the daemon's rules", () => {
  expect(show("@Hermes see #42")).toBe('<p><span class="mention mention-me">@hermes</span> see <a class="ticket-ref" href="/t/42">#42</a></p>\n');
  expect(show("`@hermes #42` @nobody a#42 me@hermes.dev")).not.toMatch(/class=/);
  expect(show("@a_b")).toContain('class="mention"');
  expect(mentions("@Hermes and @atlas, then @HERMES. _@iris_ `@no` me@x.dev @scope/pkg @bob--")).toEqual(["hermes", "atlas", "iris", "bob"]);
  expect(mentions("```\n@hermes\n```\n\n    @atlas")).toEqual([]);
});
