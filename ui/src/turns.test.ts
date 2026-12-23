import { expect, test } from "bun:test";
import { turns } from "./turns";

const tick = () => new Promise((done) => setTimeout(done, 1));

test("no more than the limit run at a time, and all of them finish", async () => {
  const run = turns(2);
  let now = 0, most = 0;
  const job = async (n: number) => { most = Math.max(most, ++now); await tick(); now--; return n; };
  expect(await Promise.all([1, 2, 3, 4, 5].map((n) => run(() => job(n))))).toEqual([1, 2, 3, 4, 5]);
  expect(most).toBe(2);
});

test("a job that fails gives its turn to the next", async () => {
  const run = turns(1);
  const bad = run(() => Promise.reject(new Error("no")));
  const good = run(async () => "yes");
  expect(bad).rejects.toThrow("no");
  expect(await good).toBe("yes");
});

test("an urgent job goes ahead, and an aborted one never starts", async () => {
  const run = turns(1);
  const ran: string[] = [];
  const job = (name: string) => async () => { ran.push(name); await tick(); };
  const gone = new AbortController();
  const jobs = [run(job("a")), run(job("b"), { signal: gone.signal }), run(job("c")), run(job("d"), { first: true })];
  gone.abort();
  await Promise.allSettled(jobs);
  expect(ran).toEqual(["a", "d", "c"]);
});
