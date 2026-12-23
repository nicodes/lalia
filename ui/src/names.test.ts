import { expect, test } from "bun:test";
import { plainName } from "./names";

test("a name cannot hide its real ending", () => {
  expect(plainName("summary\u202Egnp.exe")).toBe("summary\uFFFDgnp.exe");
  expect(plainName("a\u2067b\u200Fc\nd")).toBe("a\uFFFDb\uFFFDc\uFFFDd");
});

test("other names stay as they are", () => {
  for (const name of ["Größe – 図.png", "תמונה.png", "👩‍💻 <b>.txt"]) expect(plainName(name)).toBe(name);
});
