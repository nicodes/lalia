import { expect, test } from "bun:test";
import { amount, hourMarks, intervals, marks, periods, span } from "./stats";

test("a length of time is short and does not jump between units", () => {
  expect([0, 45, 59.6, 90, 3599, 3600, 5400, 86300, 86400, 129600, 270453, 1065274].map(span)).toEqual(["0 s", "45 s", "1 min", "2 min", "1 h", "1 h", "1.5 h", "1 day", "1 day", "1.5 days", "3.1 days", "12 days"]);
  expect(span(null)).toBe("–");
});

test("an axis has few round marks and reaches the highest value", () => {
  expect(marks(0)).toEqual([0, 1]);
  expect(marks(3)).toEqual([0, 1, 2, 3]);
  expect(marks(17)).toEqual([0, 5, 10, 15, 20]);
  for (const max of [1, 7, 41, 99, 1234, 98765, 7_400_000, 2_345_678_901]) {
    const all = marks(max);
    expect(all.at(-1)!).toBeGreaterThanOrEqual(max);
    expect(all.length).toBeLessThanOrEqual(6);
  }
});

test("tokens are short", () => {
  expect([0, 950, 12_340, 1_250_000, -3000].map(amount)).toEqual(["0", "950", "12.3K", "1.25M", "-3K"]);
});

const hours = (since: string, n: number) => Array.from({ length: n }, (_, i) => {
  const at = Date.parse(since) + i * 3_600_000;
  return { since: new Date(at).toISOString(), until: new Date(at + 3_600_000).toISOString() };
}) as never;

test("an axis of hours has few round marks and a mark at each midnight", () => {
  // 15:00 in Los Angeles, for three days.
  const stats = { series: hours("2026-12-20T23:00:00Z", 72), timezone: "America/Los_Angeles" };
  for (const most of [3, 4, 6, 9]) {
    const all = hourMarks(stats, most);
    expect(all.length).toBeLessThanOrEqual(most);
    expect(all.filter((m) => m.day).map((m) => m.i)).toEqual([9, 33, 57]);
  }
  expect(hourMarks(stats, 1).length).toBe(1);
  // The first hour can be a short one, which has no round name.
  expect(hourMarks({ series: [{ since: "2026-12-20T10:20:00Z", until: "2026-12-20T11:00:00Z" }, ...hours("2026-12-20T11:00:00Z", 3)] as never, timezone: "UTC" }, 9).map((m) => m.i)).toEqual([1, 2, 3]);
});

test("a point is called by the clock of its time zone", () => {
  const [name] = periods({ series: hours("2026-12-21T07:00:00Z", 1), bucket: "hour", timezone: "America/Los_Angeles" });
  expect(name).toContain("20");
  expect(name).toContain("59");
  expect(name).not.toContain("21");
});

test("the hour that comes twice when the clock goes back has two names", () => {
  // 0:00 to 4:00 in Los Angeles on the day of the change.
  const names = periods({ series: hours("2026-11-01T07:00:00Z", 5), bucket: "hour", timezone: "America/Los_Angeles" });
  expect(new Set(names).size).toBe(5);
  expect(names.map((n) => /P[DS]T|GMT/.test(n))).toEqual([false, true, true, false, false]);
});

test("only intervals with some points, but not too many, are offered", () => {
  const days = (n: number) => intervals(n * 86400);
  expect([days(0.25), days(1), days(3), days(7), days(30), days(90), days(900)]).toEqual([["hour"], ["hour"], ["hour", "day"], ["hour", "day"], ["day", "week"], ["day", "week", "month"], ["week", "month"]]);
});
