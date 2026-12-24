import { expect, test } from "bun:test";
import { inside } from "./links";

const at = (href: string) => inside(href, "http://127.0.0.1:7420");

test("links to one item get a short name", () => {
  expect(at("http://127.0.0.1:7420/c/general/12")).toEqual({ path: "/c/general/12", label: "#general, message 12" });
  expect(at("http://localhost:7420/t/31/443")).toEqual({ path: "/t/31/443", label: "#31, comment 443" });
  expect(at("/t/31")).toEqual({ path: "/t/31", label: "#31" });
  expect(at("http://127.0.0.1:7420/c/general?m=12")).toEqual({ path: "/c/general/12", label: "#general, message 12" });
  expect(at("http://127.0.0.1:7420/b/3?tags=ui")).toEqual({ path: "/b/3?tags=ui" });
  expect(at("http://127.0.0.1:7420/d/atlas")).toEqual({ path: "/d/atlas" });
  expect(at("http://127.0.0.1:7420/d/atlas#direct-123")).toEqual({ path: "/d/atlas#direct-123" });
});

test("everything else stays a link to outside", () => {
  for (const href of ["https://example.com/t/31", "http://127.0.0.1:8080/t/31", "https://127.0.0.1:7420/t/31", "http://127.0.0.1:7420@example.com/t/31", "http://x@127.0.0.1:7420/t/31", "//example.com/t/31", "http://127.0.0.1:7420/api/v1/files/1", "http://[", "javascript:alert(1)"])
    expect(at(href)).toBeUndefined();
  expect(inside("/t/31", "")).toBeUndefined();
});
