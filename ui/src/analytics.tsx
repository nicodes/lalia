/** How the work on one board goes: the flow, the time in each status, and the agents side by side. */
import { A, useParams, useSearchParams } from "@solidjs/router";
import { createMemo, createResource, createSignal, For, onCleanup, Show, type JSX } from "solid-js";
import { ApiError, call, type Board, type Ticket } from "./api";
import { Spread, TimeChart } from "./charts";
import { live } from "./live";
import { attempt, Dialog, Failure, useSession } from "./shared";
import { hourMarks, intervals, periods, span, tickets, type Count, type Duration, type Interval, type OpenTicket, type PeopleMetrics, type Stats } from "./stats";
import { Tokens } from "./tokens";
import { TagField, useTagFilter } from "./tags";

const PERIODS = [["", "All the time"], ["6h", "Last 6 hours"], ["24h", "Last 24 hours"], ["3", "Last 3 days"], ["7", "Last 7 days"], ["30", "Last 30 days"], ["90", "Last 90 days"]] as const;
const ZONE = Intl.DateTimeFormat().resolvedOptions().timeZone || null;
const ROWS = 10;
/** With fewer tickets, "9 of 10" says nothing. */
const FEW = 5;
type Open = (title: string, key: string) => void;

export function AnalyticsPage() {
  const params = useParams<{ id: string }>();
  const { users } = useSession();
  const [search, setSearch] = useSearchParams<{ days?: string; each?: string; agents?: string; models?: string; work?: string; review?: string; by?: string; tokens?: string }>();
  const tags = useTagFilter();
  const board = live(() => params.id, (id) => call<Board>("board.view", { board: id }), (c) => c.type === "board" && String(c.board_id) === params.id);
  const listed = (text?: string) => (text ? text.split(",").filter(Boolean) : []);
  const filters = createMemo(() => ({
    board: params.id, agents: listed(search.agents).length ? listed(search.agents) : null, models: listed(search.models).length ? listed(search.models) : null,
    tags: tags.chosen().length ? tags.chosen() : null, work_column: search.work || null, review_column: search.review || null,
  }));
  /** The length of the period in days. */
  const days = () => (/^\d+h$/.test(search.days ?? "") ? parseInt(search.days!) / 24 : Number(search.days) || 0);
  const count = async () => {
    const since = days() ? new Date(Date.now() - days() * 86_400_000).toISOString() : null;
    const ask = (interval: string | null, timezone: string | null) => call<Stats>("board.stats", { ...filters(), since, interval, timezone, full: true });
    // An old address can ask for too many points, and the daemon may not know the zone. It says which it used.
    const other = (e: unknown) => { if (!(e instanceof ApiError) || e.code !== "INVALID_INPUT") throw e; };
    return (search.each ? await ask(search.each, ZONE).catch(other) : undefined) ?? (await ask(null, ZONE).catch(other)) ?? ask(null, null);
  };
  const loaded = live(() => JSON.stringify({ ...filters(), days: days(), each: search.each }), count,
    (c) => (c.type === "ticket" || c.type === "board") && String(c.board_id) === params.id);
  // The last numbers stay until the next ones are here, so that the page does not jump.
  const stats = createMemo<Stats | undefined>((before) => loaded.value() ?? (before && String(before.board_id) === params.id ? before : undefined));
  // Hours go by also when nothing happens.
  const ticking = setInterval(() => document.visibilityState === "visible" && stats()?.bucket === "hour" && void loaded.refresh(), 60_000);
  onCleanup(() => clearInterval(ticking));
  const [behind, setBehind] = createSignal<{ title: string; key: string; scope: object }>();
  /** A key counts the points of one answer, so the question about it repeats what gave that answer. */
  const open: Open = (title, key) => {
    const { since, until, bucket, timezone } = stats()!;
    setBehind({ title, key, scope: { ...filters(), since, until, interval: bucket === "year" ? null : bucket, timezone } });
  };
  const agents = () => users().filter((u) => u.kind === "agent").map((u) => u.username).sort((a, b) => a.localeCompare(b, undefined, { numeric: true }));
  const models = () => [...new Set(users().map((u) => u.model).filter(Boolean) as string[])].sort();
  const column = (key: string) => stats()?.columns.find((c) => c.key === key)?.name ?? "";
  /** The choices in the address that name a status which is no longer there. */
  const gone = () => (board.value() ? (["work", "review"] as const).filter((name) => search[name] && !board.value()!.columns.some((c) => String(c.id) === search[name])) : []);
  const filtered = () => !!(days() || filters().agents || filters().models || filters().tags);

  return (
    <Show when={!board.error()} fallback={<Failure error={board.error()!} what="board" retry={board.refresh} />}>
      <header class="bar"><h1><A href={`/b/${params.id}`}>{board.value()?.name}</A></h1><p>Analytics</p></header>
      <div class="scroll analytics">
        <div class="create" role="group" aria-label="Filters">
          <select aria-label="Period" onChange={(e) => setSearch({ days: e.currentTarget.value || undefined, each: undefined })}><For each={PERIODS}>{([value, text]) => <option value={value} selected={value === (search.days ?? "")}>{text}</option>}</For></select>
          <Pick label="agents" all={agents()} chosen={listed(search.agents)} onChange={(names) => setSearch({ agents: names.join(",") || undefined })} />
          <Pick label="models" all={models()} chosen={listed(search.models)} onChange={(names) => setSearch({ models: names.join(",") || undefined })} />
          <TagField label="Filter by tag" board={params.id} chosen={tags.chosen()} onChange={tags.choose} />
        </div>
        <Show when={!gone().length} fallback={<div class="notice">A status that this address chose is not on this board now. <button class="link" onClick={() => setSearch(Object.fromEntries(gone().map((name) => [name, undefined])))}>Show the numbers without it</button></div>}>
          <Show when={!loaded.error() || stats()} fallback={<Failure error={loaded.error()!} what="page" retry={loaded.refresh} />}>
            <Show when={loaded.error()}>{(e) => <p class="notice">{e().message} The numbers below are older. <button class="link" onClick={loaded.refresh}>Try again</button></p>}</Show>
            <Show when={stats()} fallback={<p class="fine">Counting</p>}>
              {(s) => (
                <div class="numbers" classList={{ old: !loaded.value() }} aria-busy={!loaded.value()}>
                  <Show when={!s().ticket_count}><p class="fine">{filtered() ? "No tickets match these filters." : "This board has no tickets yet."}</p></Show>
                  <Show when={s().ticket_count}>
                    <Show when={!s().has_finished_columns}><p class="notice">No status of this board is marked as finished, so Lalia cannot say which tickets are finished. An agent can mark one with <code>lalia column update</code>.</p></Show>

                    <Show when={filters().agents || filters().models}><p class="fine">All numbers are for the tickets that these {filters().agents ? "agents" : "models"} worked on. The times are for the whole ticket, also before it was assigned to them.</p></Show>
                    <ul class="tiles">
                      <Tile label="Created" count={s().summary.created} open={open} />
                      <Tile label="Finished" count={s().summary.finished} open={open} />
                      <Tile label="Open now" count={s().summary.open} open={open} />
                      <Tile label="Went back to an earlier status" count={s().summary.rework_tickets} open={open} />
                      <Tile label="From creation to finished" time={s().summary.creation_to_finished} open={open} />
                      <Tile label={`From ${s().work_column_id ? `the first ${board.value()?.columns.find((c) => c.id === s().work_column_id)?.name ?? "work status"}` : "the first assignment"} to finished`} time={s().summary.work_start_to_finished} open={open} />
                    </ul>

                    <Flow stats={s()} column={column} open={open} onEach={(each) => setSearch({ each })} />
                    <Statuses stats={s()} open={open} />

                    <section>
                      <h2>Open tickets</h2>
                      <div class="pair">
                        <Waiting title="The oldest" about="since they were created" all={s().oldest_open} time={(t) => t.age_seconds} column={column} />
                        <Waiting title="The longest without a move" about="since they came into their status" all={s().longest_without_move} time={(t) => t.seconds_without_move} column={column} />
                      </div>
                    </section>

                    <People stats={s()} by={search.by} onBy={(by) => setSearch({ by })} open={open} columns={board.value()?.columns ?? []} work={search.work} review={search.review} onColumn={(name, id) => setSearch({ [name]: id || undefined })} />
                    <Tags stats={s()} open={open} choose={(tag) => tags.choose([tag])} />
                  </Show>
                  <Show when={s().tokens}>{(t) => <Tokens tokens={t()} stats={s()} days={days()} agents={filters().agents} models={filters().models} tagged={!!filters().tags} by={search.tokens} onBy={(by) => setSearch({ tokens: by })} />}</Show>
                </div>
              )}
            </Show>
          </Show>
        </Show>
      </div>
      <Show when={behind()}>{(b) => <Behind title={b().title} metric={b().key} scope={b().scope} onClose={() => setBehind(undefined)} />}</Show>
    </Show>
  );
}

/** Choose some of many. It stays open while choosing. */
function Pick(props: { label: string; all: string[]; chosen: string[]; onChange: (names: string[]) => void }) {
  let details!: HTMLDetailsElement;
  const close = (e: Event) => details.open && !details.contains(e.target as Node) && (details.open = false);
  document.addEventListener("pointerdown", close);
  document.addEventListener("focusin", close);
  onCleanup(() => { document.removeEventListener("pointerdown", close); document.removeEventListener("focusin", close); });
  // A chosen name that is gone stays in the list, so that it can be taken away.
  const names = () => [...new Set([...props.all, ...props.chosen])];
  return (
    <details class="pick" ref={details} onKeyDown={(e) => { if (e.key === "Escape") { details.open = false; details.querySelector("summary")!.focus(); } }}>
      <summary>{props.chosen.length === 0 ? `All ${props.label}` : props.chosen.length === 1 ? props.chosen[0] : `${props.chosen.length} ${props.label}`}</summary>
      <div class="menu-items">
        <For each={names()} fallback={<p class="fine">None yet</p>}>{(name) => <label><input type="checkbox" checked={props.chosen.includes(name)} onChange={(e) => props.onChange(e.currentTarget.checked ? [...props.chosen, name] : props.chosen.filter((n) => n !== name))} />{name}</label>}</For>
        <Show when={props.chosen.length}><button onClick={() => props.onChange([])}>Show all {props.label}</button></Show>
      </div>
    </details>
  );
}

/** A number that opens the tickets behind it. */
const Amount = (props: { title: string; of: Count | null | undefined; open: Open }) => (
  <Show when={props.of} fallback={<span class="none">–</span>}>
    {(c) => <Show when={c().tickets} fallback={<span class="none">{c().count}</span>}><button class="number-link" title={`${props.title}: show ${tickets(c().tickets)}`} onClick={() => props.open(props.title, c().key)}>{c().count.toLocaleString()}</button></Show>}
  </Show>
);

/** A median that opens the tickets behind it. The small number is how many there are. */
const Median = (props: { title: string; of: Duration | null | undefined; open: Open }) => (
  <Show when={props.of?.samples ? props.of : undefined} fallback={<span class="none">–</span>}>
    {(d) => <button class="number-link" title={`${props.title}: half took at most ${span(d().median_seconds)}, nine of ten at most ${span(d().p90_seconds)}, the longest ${span(d().max_seconds)}. Show ${tickets(d().tickets)}`} onClick={() => props.open(props.title, d().key)}>{span(d().median_seconds)} <small>{d().tickets}</small></button>}
  </Show>
);

function Tile(props: { label: string; count?: Count | null; time?: Duration | null; open: Open }) {
  const key = () => (props.count?.tickets ? props.count.key : props.time?.tickets ? props.time.key : undefined);
  const inside = () => (
    <>
      <span>{props.label}</span>
      <b>{props.count ? props.count.count.toLocaleString() : span(props.time?.median_seconds)}</b>
      <Show when={props.time?.samples}><small>median of {tickets(props.time!.tickets)}{props.time!.tickets >= FEW ? `, 9 of 10 within ${span(props.time!.p90_seconds)}` : ""}</small></Show>
    </>
  );
  return <li><Show when={key()} fallback={<div>{inside()}</div>}>{(k) => <button title="Show these tickets" onClick={() => props.open(props.label, k())}>{inside()}</button>}</Show></li>;
}

function Flow(props: { stats: Stats; column: (key: string) => string; open: Open; onEach: (each?: Interval) => void }) {
  const [at, setAt] = createSignal<number>();
  const series = () => props.stats.series;
  const names = createMemo(() => periods(props.stats));
  const marks = () => (props.stats.bucket === "hour" ? (most: number) => hourMarks(props.stats, most) : undefined);
  const choices = () => { const those: Stats["bucket"][] = intervals((Date.parse(props.stats.until) - Date.parse(props.stats.since)) / 1000); return those.includes(props.stats.bucket) ? those : [...those, props.stats.bucket]; };
  const each = () => props.stats.bucket;
  const keys = createMemo(() => props.stats.columns.filter((c) => series().some((b) => b.columns.some((o) => o.column_key === c.key && o.occupancy.count))).map((c) => c.key));
  const inside = (key: string) => series().map((b) => b.columns.find((o) => o.column_key === key)?.occupancy.count ?? 0);
  const unfinished = () => keys().filter((k) => !props.stats.columns.find((c) => c.key === k)!.finished);
  const most = createMemo(() => Math.max(1, ...unfinished().flatMap(inside)));
  return (
    <section>
      <div class="section-head">
        <h2>Flow</h2>
        <Show when={series().length && choices().length > 1}>
          <div class="switch" role="group" aria-label="Points of the charts"><For each={choices()}>{(unit) => <button aria-pressed={each() === unit} onClick={() => props.onEach(unit === "year" ? undefined : unit)}>{unit[0]!.toUpperCase() + unit.slice(1)}</button>}</For></div>
        </Show>
      </div>
      <Show when={series().length > 1} fallback={<p class="fine">{series().length ? `All of this is from one ${each()}. A trend needs at least two.` : `Only ${tickets(props.stats.ticket_count)}. A trend needs at least ${tickets(props.stats.min_trend_tickets)}.`}</p>}>
        <div class="pair">
          <figure>
            <figcaption>{props.stats.has_finished_columns ? <>Tickets <i class="key" />created and <i class="key second" />finished each {each()}</> : `Tickets created each ${each()}`}</figcaption>
            <TimeChart label={`Tickets created and finished each ${each()}`} periods={names()} marks={marks()} height={190} at={at()} onAt={setAt}
              series={[{ name: "created", as: "bars", values: series().map((b) => b.created.count) }, ...(props.stats.has_finished_columns ? [{ name: "finished", as: "bars" as const, second: true, values: series().map((b) => b.finished?.count ?? 0) }] : [])]} />
          </figure>
          <figure>
            <figcaption>Open tickets at the end of each {each()}</figcaption>
            <TimeChart label={`Open tickets at the end of each ${each()}`} periods={names()} marks={marks()} height={190} at={at()} onAt={setAt} series={[{ name: "open", as: "area", values: series().map((b) => b.open.count) }]} />
          </figure>
        </div>
        <Show when={unfinished().length}>
          <h3>In each status at the end of each {each()}</h3>
          <ul class="small-charts">
            <For each={unfinished()}>{(key) => <li><figure><figcaption>{props.column(key)}<Show when={at() !== undefined}> <b>{inside(key)[at()!]}</b></Show></figcaption><TimeChart small label={`Tickets in ${props.column(key)}`} periods={names()} marks={marks()} height={110} max={most()} at={at()} onAt={setAt} series={[{ name: "tickets", as: "area", values: inside(key) }]} /></figure></li>}</For>
          </ul>
        </Show>
        <details class="quiet-fold">
          <summary>The same numbers as a table</summary>
          <div class="wide"><table>
            <thead><tr><th scope="col">{each()[0]!.toUpperCase() + each().slice(1)}<Show when={props.stats.timezone !== ZONE}> ({props.stats.timezone})</Show></th><th scope="col">Created</th><Show when={props.stats.has_finished_columns}><th scope="col">Finished</th></Show><th scope="col">Open</th><For each={keys()}>{(k) => <th scope="col">{props.column(k)}</th>}</For></tr></thead>
            <tbody><For each={series()}>{(b, i) => (
              <tr>
                <th scope="row">{names()[i()]}</th>
                <td><Amount title={`Created, ${names()[i()]}`} of={b.created} open={props.open} /></td>
                <Show when={props.stats.has_finished_columns}><td><Amount title={`Finished, ${names()[i()]}`} of={b.finished} open={props.open} /></td></Show>
                <td><Amount title={`Open, ${names()[i()]}`} of={b.open} open={props.open} /></td>
                <For each={keys()}>{(k) => <td><Amount title={`${props.column(k)}, ${names()[i()]}`} of={b.columns.find((o) => o.column_key === k)?.occupancy} open={props.open} /></td>}</For>
              </tr>
            )}</For></tbody>
          </table></div>
        </details>
      </Show>
    </section>
  );
}

function Statuses(props: { stats: Stats; open: Open }) {
  // Nothing leaves a finished status on its way, so its time says nothing.
  const shown = () => props.stats.columns.filter((c) => !c.finished && (c.time_in_column.samples || c.waiting.samples || c.id !== null));
  const scale = createMemo(() => Math.max(1, ...shown().map((c) => c.time_in_column.p90_seconds ?? 0)));
  return (
    <section>
      <h2>Time in each status</h2>
      <p class="fine">How long tickets stayed in a status, until they left it. This includes waiting, so it is not the time of work.</p>
      <div class="wide"><table class="statuses">
        <thead><tr><th scope="col">Status</th><th scope="col" class="drawn"><i class="key" />Median <i class="key reach" />9 of 10</th><th scope="col">Median</th><th scope="col">9 of 10 within</th><th scope="col">Longest</th><th scope="col">Tickets</th><th scope="col">In it now</th><th scope="col">So far, median</th></tr></thead>
        <tbody><For each={shown()}>{(c) => (
          <tr>
            <th scope="row">{c.name}<Show when={c.key === props.stats.bottleneck_column_key}> <span class="slowest" title="It has the highest median of the statuses with at least 5 tickets">slowest</span></Show><Show when={c.aliases.length}><small>before: {c.aliases.join(", ")}</small></Show><Show when={c.id === null}><small>not on the board now</small></Show></th>
            <td class="drawn"><Spread median={c.time_in_column.median_seconds} most={c.time_in_column.p90_seconds} scale={scale()} /></td>
            <td>{span(c.time_in_column.median_seconds)}</td><td>{span(c.time_in_column.p90_seconds)}</td><td>{span(c.time_in_column.max_seconds)}</td>
            <td><Amount title={`Left ${c.name}`} of={{ count: c.time_in_column.tickets, tickets: c.time_in_column.tickets, key: c.time_in_column.key }} open={props.open} /></td>
            <td><Amount title={`In ${c.name} now`} of={{ count: c.waiting.tickets, tickets: c.waiting.tickets, key: c.waiting.key }} open={props.open} /></td>
            <td>{span(c.waiting.median_seconds)}</td>
          </tr>
        )}</For></tbody>
      </table></div>
      <Show when={props.stats.unmapped_columns.length}><p class="fine">Lalia cannot connect these old names to a status of today, so they have their own rows: {props.stats.unmapped_columns.join(", ")}.</p></Show>
    </section>
  );
}

/** Its number at once, and its title as soon as it is here. */
function TicketLink(props: { id: number }) {
  const [ticket] = createResource(() => props.id, (id) => call<Ticket>("ticket.view", { id }).catch(() => undefined));
  return <A href={`/t/${props.id}`}><span class="number">#{props.id}</span> {ticket()?.title}</A>;
}

const Waiting = (props: { title: string; about: string; all: OpenTicket[]; time: (t: OpenTicket) => number; column: (key: string) => string }) => (
  <div>
    <h3>{props.title} <small>{props.about}</small></h3>
    <ol class="waiting"><For each={props.all} fallback={<li class="fine">None</li>}>{(t) => <li><TicketLink id={t.id} /><small>{props.column(t.column_key)}</small><b>{span(props.time(t))}</b></li>}</For></ol>
  </div>
);

type By = "agents" | "models" | "roles";
const METRICS: { name: string; about: string; get: (m: PeopleMetrics) => Count | Duration | null }[] = [
  { name: "Finished", about: "Finished tickets that were assigned to them", get: (m) => m.finished },
  { name: "Open now", about: "Open tickets that are assigned to them now", get: (m) => m.open },
  { name: "Went back", about: "Tickets that went back to an earlier status while they were assigned", get: (m) => m.rework_tickets },
  { name: "Comments", about: "Comments that they wrote", get: (m) => m.comments },
  { name: "Assigned to finished", about: "From the assignment until the ticket was finished", get: (m) => m.assignment_to_finished },
  { name: "Assigned to review", about: "From the assignment until the ticket came into the review status", get: (m) => m.assignment_to_review },
  { name: "Asked to first answer", about: "From the request for a review until the first comment of the reviewer", get: (m) => m.review_request_to_response },
];
const isCount = (v: Count | Duration): v is Count => "count" in v;
const worth = (v: Count | Duration | null) => (v ? (isCount(v) ? v.count : v.median_seconds) : null);

function People(props: { stats: Stats; by?: string; onBy: (by?: By) => void; open: Open; columns: Board["columns"]; work?: string; review?: string; onColumn: (name: "work" | "review", id: string) => void }) {
  const by = (): By => (props.by === "models" || props.by === "roles" ? props.by : "agents");
  const [order, setOrder] = createSignal({ metric: 0, up: false });
  const [whole, setWhole] = createSignal(false);
  const rows = createMemo(() => {
    const all = by() === "agents" ? props.stats.agents.map((a) => ({ name: a.username, note: a.model, metrics: a.metrics })) : props.stats[by() as "models" | "roles"].map((g) => ({ name: g.name, note: null, metrics: g.metrics }));
    const get = (m: PeopleMetrics) => worth(METRICS[order().metric]!.get(m));
    // Nothing to compare comes last, in both directions.
    return all.toSorted((a, b) => {
      const [x, y] = [get(a.metrics), get(b.metrics)];
      return x === null || y === null ? Number(x === null) - Number(y === null) : (order().up ? x - y : y - x) || a.name.localeCompare(b.name, undefined, { numeric: true });
    });
  });
  const metrics = () => METRICS.map((m, i) => ({ ...m, i })).filter((m) => m.name !== "Assigned to review" || props.stats.review_column_id !== null).filter((m) => props.stats.has_finished_columns || !/inished/.test(m.name));
  const choice = (name: "work" | "review", label: string, none: string, chosen?: string) => (
    <label>{label} <select onChange={(e) => props.onColumn(name, e.currentTarget.value)}><option value="">{none}</option><For each={props.columns}>{(c) => <option value={c.id} selected={String(c.id) === chosen}>{c.name}</option>}</For></select></label>
  );
  return (
    <section>
      <div class="section-head">
        <h2>Compare</h2>
        <div class="switch" role="group" aria-label="Compare"><For each={["agents", "models", "roles"] as By[]}>{(b) => <button aria-pressed={by() === b} onClick={() => props.onBy(b === "agents" ? undefined : b)}>{b[0]!.toUpperCase() + b.slice(1)}</button>}</For></div>
      </div>
      <p class="fine">Times are medians, with the number of tickets beside them. With few tickets, a difference can be chance.</p>
      <div class="wide"><table class="people">
        <thead><tr><th scope="col">{{ agents: "Agent", models: "Model", roles: "Role" }[by()]}</th>
          <For each={metrics()}>{(m) => <th scope="col" aria-sort={order().metric === m.i ? (order().up ? "ascending" : "descending") : undefined}><button title={m.about} onClick={() => setOrder((o) => ({ metric: m.i, up: o.metric === m.i ? !o.up : false }))}>{m.name}</button></th>}</For></tr></thead>
        <tbody><For each={rows().slice(0, whole() ? undefined : ROWS)} fallback={<tr><td colSpan={9} class="fine">Nobody worked on these tickets.</td></tr>}>{(r) => (
          <tr>
            <th scope="row"><Show when={by() === "agents"} fallback={r.name}><A href={`/a/${r.name}`}>{r.name}</A></Show><Show when={r.note}><small>{r.note}</small></Show></th>
            <For each={metrics()}>{(m) => {
              const value = () => m.get(r.metrics);
              const title = () => `${m.name}, ${r.name}`;
              return (
                <td>
                  <Show when={value()} fallback={<span class="none">–</span>}>{(v) => (isCount(v()) ? <Amount title={title()} of={v() as Count} open={props.open} /> : <Median title={title()} of={v() as Duration} open={props.open} />)}</Show>
                </td>
              );
            }}</For>
          </tr>
        )}</For></tbody>
      </table></div>
      <Show when={rows().length > ROWS}><button class="link" onClick={() => setWhole(!whole())}>{whole() ? "Show fewer" : `Show all ${rows().length}`}</button></Show>
      <div class="choices">
        {choice("work", "Work starts with", "the first assignment", props.work)}
        {choice("review", "The review status is", "not chosen", props.review)}
      </div>
    </section>
  );
}

function Tags(props: { stats: Stats; open: Open; choose: (tag: string) => void }) {
  const [whole, setWhole] = createSignal(false);
  const rows = createMemo(() => props.stats.tags.toSorted((a, b) => b.summary.created.count - a.summary.created.count || a.name.localeCompare(b.name)));
  const statuses = () => props.stats.columns.filter((c) => !c.finished && c.time_in_column.samples);
  return (
    <Show when={rows().length}>
      <section>
        <h2>Tags</h2>
        <p class="fine">The time from creation to finished and the time in each status, for each tag. Times are medians, with the number of tickets beside them.</p>
        <div class="wide"><table>
          <thead><tr><th scope="col">Tag</th><th scope="col">Created</th><Show when={props.stats.has_finished_columns}><th scope="col">Finished</th></Show><th scope="col">Open now</th><Show when={props.stats.has_finished_columns}><th scope="col">Creation to finished</th></Show><For each={statuses()}>{(c) => <th scope="col">{c.name}</th>}</For></tr></thead>
          <tbody><For each={rows().slice(0, whole() ? undefined : ROWS)}>{(t) => (
            <tr>
              <th scope="row"><button class="tag" title="Show only tickets with this tag" onClick={() => props.choose(t.name)}>{t.name}</button></th>
              <td><Amount title={`Created, ${t.name}`} of={t.summary.created} open={props.open} /></td>
              <Show when={props.stats.has_finished_columns}><td><Amount title={`Finished, ${t.name}`} of={t.summary.finished} open={props.open} /></td></Show>
              <td><Amount title={`Open, ${t.name}`} of={t.summary.open} open={props.open} /></td>
              <Show when={props.stats.has_finished_columns}><td><Median title={`Creation to finished, ${t.name}`} of={t.summary.creation_to_finished} open={props.open} /></td></Show>
              <For each={statuses()}>{(c) => <td><Median title={`In ${c.name}, ${t.name}`} of={t.columns.find((x) => x.column_key === c.key)?.time_in_column} open={props.open} /></td>}</For>
            </tr>
          )}</For></tbody>
        </table></div>
        <Show when={rows().length > ROWS}><button class="link" onClick={() => setWhole(!whole())}>{whole() ? "Show fewer" : `Show all ${rows().length}`}</button></Show>
      </section>
    </Show>
  );
}

/** The tickets behind one number, asked for with the same filters and the same end. */
function Behind(props: { title: string; metric: string; scope: object; onClose: () => void }): JSX.Element {
  const [ids, setIds] = createSignal<number[]>([]);
  const [next, setNext] = createSignal<number | null>(null);
  const [reading, setReading] = createSignal(false);
  const read = async (after: number | null) => {
    setReading(true);
    try {
      const page = await call<{ data: number[]; next_after_id: number | null }>("board.stats", { ...props.scope, drilldown: props.metric, after_id: after, limit: 25 });
      setIds((now) => [...now, ...page.data]);
      setNext(page.next_after_id);
      return true;
    } finally { setReading(false); }
  };
  const [first, { refetch }] = createResource(() => read(null));
  return (
    <Dialog title={props.title} onClose={props.onClose}>
      <Show when={!first.error} fallback={<p class="notice">The tickets did not load. <button class="link" onClick={() => refetch()}>Try again</button></p>}>
        <ul class="behind"><For each={ids()} fallback={<li class="fine">{first.loading ? "Looking" : "No tickets"}</li>}>{(id) => <li><TicketLink id={id} /></li>}</For></ul>
        <Show when={next()}>{(after) => <button class="link" disabled={reading()} onClick={() => attempt(() => read(after()))}>Show more</button>}</Show>
      </Show>
    </Dialog>
  );
}
