import type { Board, Ticket } from "./api";

export function boardColumns(boards: Board[]) {
  const order: string[] = [];
  const names = new Map<string, string>();
  const sources = new Map<number, { board: Board; columns: Map<number, string> }>();

  for (const board of boards.toSorted((a, b) => a.id - b.id)) {
    const columns = new Map<number, string>();
    sources.set(board.id, { board, columns });
    const workflow = board.columns.filter((column) => !column.finished)
      .sort((a, b) => a.position - b.position || a.id - b.id);

    // Insert new stages before the next shared stage. Preserve earlier boards'
    // order when two boards disagree about the order of their shared stages.
    let before = order.length;
    for (const column of workflow.reverse()) {
      const key = column.name.toLowerCase();
      columns.set(column.id, key);
      const known = order.indexOf(key);
      if (known >= 0) {
        before = known;
      } else {
        order.splice(before, 0, key);
        names.set(key, column.name);
      }
    }
  }
  return { order, names, sources };
}

export function ticketsByStage(tickets: Ticket[], sources: ReturnType<typeof boardColumns>["sources"]) {
  const stages = new Map<string, Ticket[]>();
  for (const ticket of tickets) {
    const key = sources.get(ticket.board_id)?.columns.get(ticket.column_id);
    if (key === undefined) continue;
    const stage = stages.get(key);
    if (stage) stage.push(ticket);
    else stages.set(key, [ticket]);
  }
  for (const stage of stages.values()) {
    stage.sort((a, b) => a.board_id - b.board_id || a.position - b.position || a.id - b.id);
  }
  return stages;
}
