import { expect, test } from "bun:test";
import type { Board, Ticket } from "./api";
import { boardColumns, ticketsByStage } from "./board-columns";

const board = (id: number, stages: string[], finished?: string): Board => ({
  id, name: `Project ${id}`, description: "", created_by: "sam", archived_at: null,
  columns: stages.map((name, position) => ({
    id: id * 10 + position, board_id: id, name, position, description: "",
    ticket_count: 0, archived_count: 0, finished: name === finished,
  })),
});

const ticket = (id: number, board_id: number, column_id: number, position: number, status: Ticket["status"] = "open"): Ticket => ({
  id, board_id, column_id, position, status, board: "", column: "Backlog", title: `Ticket ${id}`,
  description: "", tags: [], assignees: [], reviewers: [], created_by: "sam", prs: [], comment_count: 0,
  created_at: "", updated_at: "", closed_at: null, redacted_at: null, archived_at: null,
  board_archived_at: null, files: [], reactions: [],
});

test("workflow merges exact names regardless of case and places custom stages in board order", () => {
  const first = board(1, ["Backlog", "In Progress", "Done"], "Done");
  const second = board(2, ["backlog", "Design", "In progress", "QA hold"]);
  const third = board(3, ["IN PROGRESS", "Backlog", "QA-hold"]);
  const result = boardColumns([third, first, second]);
  expect(result.order.map((key) => result.names.get(key))).toEqual([
    "Backlog", "Design", "In Progress", "QA hold", "QA-hold",
  ]);
  expect(result.sources.get(1)?.columns.has(12)).toBe(false);
  expect(result.sources.get(2)?.columns.get(22)).toBe("in progress");
});

test("tickets use their source board and column IDs, with closed tickets in the same order", () => {
  const first = board(1, ["Backlog", "Verification", "Done"], "Done");
  const second = { ...board(2, ["Verification"]), archived_at: "2026-01-01" };
  const { sources } = boardColumns([first, second]);
  const stages = ticketsByStage([
    ticket(8, 2, 20, 0),
    ticket(7, 1, 11, 8, "closed"),
    ticket(6, 1, 11, 2),
    ticket(9, 1, 11, 2),
    ticket(5, 1, 20, 0),
    ticket(4, 1, 12, 0),
  ], sources);
  expect([...stages.keys()]).toEqual(["verification"]);
  expect(stages.get("verification")?.map((ticket) => ticket.id)).toEqual([6, 9, 7, 8]);
});
