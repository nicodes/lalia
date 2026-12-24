import { expect, test } from "bun:test";
import { attempt, confirmed, type Draft, found, load, save } from "./drafts";

const storage = () => {
  const kept = new Map<string, string>();
  return { kept, getItem: (k: string) => kept.get(k) ?? null, setItem: (k: string, v: string) => void kept.set(k, v), removeItem: (k: string) => void kept.delete(k) };
};
let keys = 0;
const key = () => `key-${++keys}`;
const mine = (id: number, body: string) => ({ id, from_person: true, body });

test("a text stays until it is sent, each conversation its own", () => {
  const store = storage();
  save(store, "ada.atlas", { text: "Is it\nready?" });
  expect(load(store, "ada.atlas").text).toBe("Is it\nready?");
  expect(load(store, "ada.hermes").text).toBe("");
  save(store, "ada.atlas", { text: "" });
  expect(store.kept.size).toBe(0);
});

test("a damaged draft is an empty one", () => {
  const store = storage();
  for (const bad of ["{", "7", "[]", '{"text":4}']) {
    store.setItem("lalia.draft.ada.atlas", bad);
    expect(load(store, "ada.atlas")).toEqual({ text: "" });
  }
});

test("the same text again has the same key, also after a reload, and a different text has its own", () => {
  const store = storage();
  const first = attempt({ text: "Ready?" }, 10, key);
  save(store, "x", { text: "Ready?", tried: first });
  // The conversation went on, but what counts is what was there before the first attempt.
  expect(attempt(load(store, "x"), 25, key)).toEqual(first);
  expect(attempt({ text: "Ready now?", tried: first }, 10, key).key).not.toBe(first.key);
});

test("a confirmed text goes away, and what was written meanwhile stays", () => {
  const sent = attempt({ text: "One" }, 0, key);
  expect(confirmed({ text: "One", tried: sent }, sent)).toEqual({ text: "" });
  expect(confirmed({ text: "One\nTwo", tried: sent }, sent)).toEqual({ text: "Two" });
  expect(confirmed({ text: "Something else", tried: sent }, sent)).toEqual({ text: "Something else" });
});

test("a text whose answer got lost is found in the conversation", () => {
  const tried = attempt({ text: "yes" }, 10, key);
  const draft: Draft = { text: "yes", tried };
  // The same word from before, or from the agent, is not this one.
  expect(found(draft, [mine(9, "yes"), { id: 12, from_person: false, body: "yes" }, mine(13, "no")])).toBeUndefined();
  expect(found(draft, [mine(9, "yes"), mine(11, "yes")])).toEqual({ text: "" });
  const question_answer = { id: 11, request_id: 10, request_url: "/d/guide-1#direct-10", answers: [] };
  expect(found(draft, [{ ...mine(11, "yes"), question_answer }])).toBeUndefined();
  expect(found({ text: "yes, but later", tried }, [mine(11, "yes")])).toEqual({ text: "yes, but later" });
  expect(found({ text: "yes" }, [mine(11, "yes")])).toBeUndefined();
  // Without knowing what was there before, the same word can be an old one.
  expect(found({ text: "yes", tried: attempt({ text: "yes" }, null, key) }, [mine(11, "yes")])).toBeUndefined();
});
