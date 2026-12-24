import { A } from "@solidjs/router";
import { createMemo, For, Show } from "solid-js";
import { all, type Board, type Ticket } from "./api";
import { ShowClosed, TicketCard, useShowClosed } from "./board";
import { boardColumns, ticketsByStage } from "./board-columns";
import { live } from "./live";
import { Empty, Failure } from "./shared";

export function AllBoardsPage() {
  const { showClosed, setShowClosed, status } = useShowClosed();
  const boards = live(() => 1, async () => (await Promise.all([
    all<Board>("board.list", { archived: false }),
    all<Board>("board.list", { archived: true }),
  ])).flat(), (change) => change.type === "board");
  const tickets = live(status, (status) => all<Ticket>("ticket.list", { status, include_archived_boards: true }),
    (change) => ["board", "ticket", "redacted"].includes(change.type));

  const workflow = createMemo(() => boardColumns(boards.value() ?? []));
  const stages = createMemo(() => ticketsByStage(tickets.value() ?? [], workflow().sources));
  const hasTickets = () => stages().size > 0;
  const pending = () => !boards.value() || !tickets.value();

  return (
    <>
      <header class="bar all-boards-bar">
        <h1>All boards tickets</h1>
        <p>Active and archived boards</p>
        <A class="bar-link" href="/analytics">All boards analytics</A>
      </header>
      <div class="filter-bar">
        <ShowClosed checked={showClosed()} onChange={setShowClosed} />
      </div>
      <Show when={boards.error() || tickets.error()} fallback={
        <>
          <Show when={pending()}><p class="empty" role="status">Loading tickets…</p></Show>
          <Show when={!pending() && !hasTickets()}>
            <Empty title={!boards.value()?.length ? "No boards yet" : showClosed() ? "No tickets" : "No open tickets"} />
          </Show>
          <Show when={workflow().order.length}>
            <section class="board" aria-label="Workflow columns" tabIndex={0}>
              <For each={workflow().order}>{(key) => {
                const cards = () => stages().get(key) ?? [];
                const name = () => workflow().names.get(key);
                return (
                  <section class="column" classList={{ bare: !cards().length }} aria-label={name()}>
                    <header><h2 title={name()}>{name()} <span>{cards().length}</span></h2></header>
                    <ul>
                      <For each={cards()}>{(ticket) => <TicketCard ticket={ticket} boardName={workflow().sources.get(ticket.board_id)?.board.name} />}</For>
                      <Show when={hasTickets() && !cards().length}><li class="column-empty">No tickets</li></Show>
                    </ul>
                  </section>
                );
              }}</For>
            </section>
          </Show>
        </>
      }>{(error) => <Failure error={error()} what={boards.error() ? "board list" : "ticket list"} retry={boards.error() ? boards.refresh : tickets.refresh} />}</Show>
    </>
  );
}
