import { expect, test } from "bun:test";
import { marks, span } from "./stats";

test("a length of time is short and does not jump between units", () => {
  expect([0, 45, 59.6, 90, 3599, 3600, 5400, 86300, 86400, 129600, 270453, 1065274].map(span)).toEqual(["0 s", "45 s", "1 min", "2 min", "1 h", "1 h", "1.5 h", "1 day", "1 day", "1.5 days", "3.1 days", "12 days"]);
  expect(span(null)).toBe("–");
});

test("an axis has few round marks and reaches the highest value", () => {
  expect(marks(0)).toEqual([0, 1]);
  expect(marks(3)).toEqual([0, 1, 2, 3]);
  expect(marks(17)).toEqual([0, 5, 10, 15, 20]);
  for (const max of [1, 7, 41, 99, 1234, 98765]) {
    const all = marks(max);
    expect(all.at(-1)!).toBeGreaterThanOrEqual(max);
    expect(all.length).toBeLessThanOrEqual(6);
  }
});
