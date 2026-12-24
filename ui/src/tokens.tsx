/** The tokens that agents reported: on the page of a ticket, and for a whole board. */
import { A } from "@solidjs/router";
import { createMemo, createSignal, For, onCleanup, Show, type JSX } from "solid-js";
import { call, type Ticket } from "./api";
import { TimeChart } from "./charts";
import { Few, PersonName } from "./shared";
import { amount, hourMarks, periods, type Stats, type TokenStats, type TokenSum, type Unattributed, type Unreported } from "./stats";

const ROWS = 10;
/** The daemon sends at most this many tickets. */
const MOST = 50;

const Amount = (props: { n: number | null | undefined }) => <Show when={props.n != null} fallback={<span class="none">–</span>}><span classList={{ none: !props.n }} title={props.n!.toLocaleString()}>{amount(props.n!)}</span></Show>;

/** How a sum came about, where Lalia did not count all of it for this one ticket. */
function origin(t: TokenSum): string {
  const part = (n: number, name: string) => n !== 0 && (n === t.total ? name : `${amount(n)} ${name}`);
  return [part(t.self_reported, "self-reported"), part(t.divided, "divided")].filter(Boolean).join(", ");
}

export function TicketTokens(props: NonNullable<Ticket["tokens"]>) {
  const agents = createMemo(() => props.agents.toSorted((a, b) => b.tokens.total - a.tokens.total || a.username.localeCompare(b.username, undefined, { numeric: true })));
  const of = (name: string) => agents().find((a) => a.username === name)?.tokens;
  return (
    <>
      <dt>Tokens</dt>
      <dd class="spent">
        <p><b title={props.sum.total.toLocaleString()}>{amount(props.sum.total)}</b><Show when={props.sum.cached}> <small title={props.sum.cached.toLocaleString()}>and {amount(props.sum.cached)} from the cache</small></Show></p>
        <Few all={agents().map((a) => a.username)}>{(name) => <><PersonName name={name} /><Show when={of(name)}>{(t) => <span><Amount n={t().total} /> <small>{origin(t())}</small></span>}</Show></>}</Few>
      </dd>
    </>
  );
}

type By = "tickets" | "agents" | "models" | "tags";
const BY: By[] = ["tickets", "agents", "models", "tags"];
const ONE = { tickets: "Ticket", agents: "Agent", models: "Model", tags: "Tag" };
interface Row { name: JSX.Element; note?: string | null; tokens: TokenSum; finished?: number; median?: number | null }

export function Tokens(props: { tokens: TokenStats; stats: Stats; by?: string; onBy: (by?: By) => void }) {
  const empty = () => !props.tokens.agents.length;
  const by = (): By => BY.find((b) => b === props.by) ?? "tickets";
  const [whole, setWhole] = createSignal(false);
  const [at, setAt] = createSignal<number>();
  const names = createMemo(() => periods(props.stats));
  const each = () => props.stats.bucket;
  const spent = () => props.stats.series.map((b) => b.tokens ?? 0);
  const rows = createMemo((): Row[] => {
    const t = props.tokens;
    const most = (all: Row[]) => all.sort((a, b) => b.tokens.total - a.tokens.total);
    switch (by()) {
      case "tickets": return most([
        ...t.tickets.map((x) => ({ name: <A href={`/t/${x.id}`} title={x.title}><span class="number">#{x.id}</span> {x.title}</A>, tokens: x.tokens })),
        ...(t.no_ticket.total || t.no_ticket.cached ? [{ name: "Without a ticket", tokens: t.no_ticket }] : []),
      ]);
      case "agents": return most(t.agents.map((a) => ({ name: <A href={`/a/${a.username}`}>{a.username}</A>, note: a.model, tokens: a.tokens })));
      case "models": return most(t.models.map((m) => ({ name: m.name, tokens: m.tokens, finished: m.finished_tickets, median: m.median_per_finished_ticket })));
      case "tags": return most(t.tags.map((x) => ({ name: x.name, tokens: x.tokens })));
    }
  });
  const scale = createMemo(() => by() === "agents" ? Math.max(1, props.tokens.sum.total) : Math.max(1, ...rows().map((row) => row.tokens.total)));
  const part = (n: number) => (n / scale()) * 100;
  const about = () => ({
    tickets: props.tokens.tickets.length >= MOST ? `The ${MOST} tickets with the most tokens.` : "",
    agents: "", tags: "A ticket with two tags is in both rows.",
    models: "The median counts this model’s tokens for each closed ticket.",
  })[by()];
  return (
    <section class="tokens">
      <h2>Reported tokens</h2>
      <Show when={!empty()} fallback={<p class="fine">No tokens are reported here. An agent can report them with <code>lalia tokens report</code>.</p>}>
      <ul class="tiles">
        <Tile label="Input and output" n={props.tokens.sum.total}>{amount(props.tokens.sum.input)} input, {amount(props.tokens.sum.output)} output</Tile>
        <Tile label="Read again from the cache" n={props.tokens.sum.cached}>not in the other numbers</Tile>
        <Tile label="Without a ticket" n={props.tokens.no_ticket.total} />
        <Tile label="Divided between tickets" n={props.tokens.sum.divided} />
        <Tile label="Self-reported" n={props.tokens.sum.self_reported}>numbers that Lalia did not count</Tile>
      </ul>
      <Show when={props.stats.series.length > 1 && spent().some(Boolean)}>
        <figure>
          <figcaption>Tokens reported each {each()}</figcaption>
          <TimeChart label={`Tokens reported each ${each()}`} periods={names()} marks={each() === "hour" ? (most) => hourMarks(props.stats, most) : undefined} height={170} at={at()} onAt={setAt} write={amount} series={[{ name: "tokens", as: "bars", values: spent() }]} />
        </figure>
      </Show>
      <div class="section-head"><div class="switch" role="group" aria-label="Tokens for each"><For each={BY}>{(b) => <button aria-pressed={by() === b} onClick={() => { setWhole(false); props.onBy(b === "tickets" ? undefined : b); }}>{b[0]!.toUpperCase() + b.slice(1)}</button>}</For></div></div>
      </Show>
      <Show when={about()}>{(text) => <p class="fine">{text()}</p>}</Show>
      <Show when={!empty()}><div class="wide"><table>
        <thead><tr>
          <th scope="col">{ONE[by()]}</th><th scope="col" class="drawn" aria-label={by() === "agents" ? "Share of reported tokens" : "Relative tokens"} /><th scope="col">Tokens</th><th scope="col">Input</th><th scope="col">Output</th><th scope="col">From the cache</th>
          <Show when={by() === "models"}><th scope="col">Closed tickets</th><th scope="col">Median for each</th></Show>
          <th scope="col">Divided</th><th scope="col">Self-reported</th>
        </tr></thead>
        <tbody><For each={rows().slice(0, whole() ? undefined : ROWS)} fallback={<tr><td colSpan={10} class="fine">Nothing is reported.</td></tr>}>{(r) => (
          <tr>
            <th scope="row">{r.name}<Show when={r.note}><small>{r.note}</small></Show></th>
            <td class="drawn">
              <span class="shares" title={by() === "agents" ? `${part(r.tokens.total).toFixed(2)}% of reported tokens` : undefined}>
                <Show when={r.tokens.total > 0}><i style={{ width: `${part(r.tokens.total)}%` }} /></Show>
                <Show when={by() === "agents"}><span class="hidden">{part(r.tokens.total).toFixed(2)}%</span></Show>
              </span>
            </td>
            <td><Amount n={r.tokens.total} /></td><td><Amount n={r.tokens.input} /></td><td><Amount n={r.tokens.output} /></td><td><Amount n={r.tokens.cached} /></td>
            <Show when={by() === "models"}><td>{r.finished}</td><td><Amount n={r.median} /></td></Show>
            <td><Amount n={r.tokens.divided} /></td><td><Amount n={r.tokens.self_reported} /></td>
          </tr>
        )}</For></tbody>
      </table></div></Show>
      <Show when={rows().length > ROWS}><button class="link" onClick={() => setWhole(!whole())}>{whole() ? "Show fewer" : `Show all ${rows().length}`}</button></Show>
    </section>
  );
}

const Tile = (props: { label: string; n: number | undefined; children?: JSX.Element }) => <li><div><span>{props.label}</span><b><Amount n={props.n} /></b><Show when={props.children}><small>{props.children}</small></Show></div></li>;

const WHEN = new Intl.DateTimeFormat([], { dateStyle: "medium", timeStyle: "short" });
const Bound = (props: { at: string }) => <time dateTime={props.at} title={props.at}>{WHEN.format(new Date(props.at))}</time>;

export function UnattributedTokens(props: {
  stats: Stats; days: number; ready: boolean; agents: string[] | null; models: string[] | null;
}) {
  const [scan, setScan] = createSignal<{ state: "loading" | "failed" } | { state: "counted"; result: Unattributed }>();
  const [whole, setWhole] = createSignal(false);
  const portfolio = () => props.stats.board_id === null;
  let present = true;
  onCleanup(() => { present = false; });

  const count = async () => {
    if (!props.ready || scan()?.state === "loading") return;
    const { board_id, since, until } = props.stats;
    // The report starts at the first board activity when no period is selected.
    // An account can have uncovered usage from before that activity.
    const bounds = { since: props.days ? since : null, until };
    setScan({ state: "loading" });
    setWhole(false);
    try {
      const result = board_id === null
        ? (await call<{ unattributed?: Unattributed }>("board.stats-all", { ...bounds, unreported: true })).unattributed
        : { scope: "board_participants" as const, ...bounds,
            agents: (await call<{ data: Unreported[] }>("tokens.unreported", { board: String(board_id), ...bounds })).data };
      if (present) setScan(result ? { state: "counted", result } : { state: "failed" });
    } catch {
      if (present) setScan({ state: "failed" });
    }
  };

  const counted = () => {
    const current = scan();
    return current?.state === "counted" ? current.result : undefined;
  };
  const rows = createMemo(() => {
    const agents = props.agents?.map((name) => name.toLowerCase());
    return (counted()?.agents ?? []).filter((row) =>
      (!agents || agents.includes(row.username.toLowerCase())) && (!props.models || props.models.includes(row.model ?? "")))
      .sort((a, b) => (b.tokens?.total ?? -1) - (a.tokens?.total ?? -1) || a.username.localeCompare(b.username, undefined, { numeric: true }));
  });
  const total = () => rows().reduce((sum, row) => sum + (row.tokens?.total ?? 0), 0);
  const partial = () => rows().some((row) => row.state === "unavailable" || row.note);
  const unavailable = () => rows().every((row) => row.state === "unavailable");

  return (
    <section class="account-tokens" aria-labelledby="account-tokens-heading">
      <div class="section-head">
        <h2 id="account-tokens-heading">Unattributed account usage</h2>
        <button type="button" disabled={!props.ready || scan()?.state === "loading"} onClick={() => void count()}>
          {scan()?.state === "loading" ? "Counting…" : counted() ? "Count again" : scan()?.state === "failed" ? "Try again" : "Count unattributed usage"}
        </button>
      </div>
      <p class="fine">
        {portfolio() ? "Count each participating agent once across the portfolio." : "Count agents who participated on this board."}{" "}
        The usage comes from their linked accounts and has no board or ticket attribution.
      </p>
      <Show when={scan()?.state === "loading"}><p class="fine" role="status">Reading linked account usage…</p></Show>
      <Show when={scan()?.state === "failed"}><p class="notice" role="status">The account usage count did not load.</p></Show>
      <Show when={counted()}>{(report) => (
        <>
          <p class="fine">
            <Show when={report().since}>{(since) => <>From <Bound at={since()} /> until </>}</Show>
            <Show when={!report().since}>All linked history before </Show>
            <Bound at={report().until} />
          </p>
          <Show when={rows().length} fallback={<p class="fine">{report().agents.length ? "No participating agents match these filters." : "No participating agents found."}</p>}>
            <p role="status">
              <Show when={!unavailable()} fallback="Account usage is unavailable for these agents.">
                <Show when={partial()}>At least </Show><b><Amount n={total()} /></b> input and output tokens.
              </Show>
            </p>
            <table aria-label="Unattributed tokens by account">
              <thead><tr><th scope="col">Agent</th><th scope="col">Input and output tokens</th></tr></thead>
              <tbody>
                <For each={rows().slice(0, whole() ? undefined : ROWS)}>{(row) => (
                  <tr>
                    <th scope="row"><A href={`/a/${row.username}`}>{row.username}</A><Show when={row.model}>{(model) => <small>{model()}</small>}</Show></th>
                    <td>
                      <Show when={row.state === "ok"} fallback={<span class="none">Unavailable</span>}>
                        <Show when={row.note}>At least </Show><Amount n={row.tokens?.total} />
                        <Show when={row.note}>{(note) => <small>{note()}</small>}</Show>
                      </Show>
                    </td>
                  </tr>
                )}</For>
              </tbody>
            </table>
            <Show when={rows().length > ROWS}>
              <button type="button" class="link" onClick={() => setWhole(!whole())}>{whole() ? "Show fewer" : `Show all ${rows().length}`}</button>
            </Show>
          </Show>
        </>
      )}</Show>
    </section>
  );
}
