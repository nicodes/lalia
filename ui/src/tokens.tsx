/** The tokens that agents reported: on the page of a ticket, and for a whole board. */
import { A } from "@solidjs/router";
import { createEffect, createMemo, createSignal, For, on, Show, type JSX } from "solid-js";
import { call, type Ticket } from "./api";
import { TimeChart } from "./charts";
import { Few, PersonName } from "./shared";
import { amount, hourMarks, periods, type Stats, type TokenStats, type TokenSum, type Unreported } from "./stats";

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
interface Row { name: JSX.Element; note?: string | null; tokens: TokenSum | null; missing?: Unreported; finished?: number; median?: number | null }

export function Tokens(props: { tokens: TokenStats; stats: Stats; /** The length of the period, or 0 for all the time. */ days: number; agents: string[] | null; models: string[] | null; tagged: boolean; by?: string; onBy: (by?: By) => void }) {
  /** Then only the agents with tokens that no report covers can say something. */
  const empty = () => !props.tokens.agents.length;
  const by = (): By => (empty() ? "agents" : BY.find((b) => b === props.by) ?? "tickets");
  const [whole, setWhole] = createSignal(false);
  const [at, setAt] = createSignal<number>();
  const names = createMemo(() => periods(props.stats));
  const each = () => props.stats.bucket;
  const spent = () => props.stats.series.map((b) => b.tokens ?? 0);

  // Lalia reads the logs for this, which can take a while. So it is asked for apart, and only after a report or for another period.
  const [unreported, setUnreported] = createSignal<Unreported[]>();
  const [failed, setFailed] = createSignal(false);
  let turn = 0;
  const count = async () => {
    const mine = ++turn;
    setFailed(false);
    try {
      const { data } = await call<{ data: Unreported[] }>("tokens.unreported", { board: String(props.stats.board_id), since: props.days ? props.stats.since : null, until: null });
      if (mine === turn) setUnreported(data);
    } catch { if (mine === turn) { setUnreported(undefined); setFailed(true); } }
  };
  createEffect(on(() => `${props.stats.board_id} ${props.days}`, () => setUnreported(undefined)));
  createEffect(on(() => [props.stats.board_id, props.days, props.tagged, JSON.stringify(props.tokens.sum)].join(" "), () => { if (!props.tagged) void count(); }));
  /** Nobody knows the tag of work that no report covers. */
  const missing = createMemo(() => (props.tagged ? undefined : unreported()?.filter((u) => (!props.agents || props.agents.includes(u.username)) && (!props.models || props.models.includes(u.model ?? "")))));
  const unread = () => missing()?.filter((u) => u.state === "unavailable").length ?? 0;
  /** Nobody can be read, so the number is not 0 but not known. */
  const blind = () => unread() > 0 && unread() === missing()!.length;
  /** An older session of an agent cannot be read, so its number is too low. */
  const low = () => !!missing()?.some((u) => u.note);
  const uncovered = () => (blind() ? undefined : missing()?.reduce((sum, u) => sum + (u.tokens?.total ?? 0), 0));

  /** An agent that reported little and has much left is as important as one that reported it. */
  const whose = (r: Row) => (r.tokens?.total ?? 0) + (r.missing?.tokens?.total ?? 0);
  const rows = createMemo((): Row[] => {
    const t = props.tokens;
    const most = (all: Row[]) => all.sort((a, b) => whose(b) - whose(a) || Number(!a.tokens) - Number(!b.tokens));
    switch (by()) {
      case "tickets": return most([
        ...t.tickets.map((x) => ({ name: <A href={`/t/${x.id}`} title={x.title}><span class="number">#{x.id}</span> {x.title}</A>, tokens: x.tokens })),
        ...(t.no_ticket.total || t.no_ticket.cached ? [{ name: "Without a ticket", tokens: t.no_ticket }] : []),
      ]);
      case "agents": {
        const left = [...(missing() ?? [])];
        const take = (name: string, model: string | null) => { const i = left.findIndex((u) => u.username === name && u.model === model); return i < 0 ? undefined : left.splice(i, 1)[0]; };
        const link = (name: string) => <A href={`/a/${name}`}>{name}</A>;
        const known = t.agents.map((a) => ({ name: link(a.username), note: a.model, tokens: a.tokens, missing: take(a.username, a.model) }));
        return most([...known, ...left.filter((u) => u.tokens?.total || u.note || u.state === "unavailable").map((u) => ({ name: link(u.username), note: u.model, tokens: null, missing: u }))]);
      }
      case "models": return most(t.models.map((m) => ({ name: m.name, tokens: m.tokens, finished: m.finished_tickets, median: m.median_per_finished_ticket })));
      case "tags": return most(t.tags.map((x) => ({ name: x.name, tokens: x.tokens })));
    }
  });
  const scale = createMemo(() => Math.max(1, ...rows().map(whose)));
  const part = (n: number | undefined) => `${Math.max(0, ((n ?? 0) / scale()) * 100)}%`;
  const about = () => ({
    tickets: props.tokens.tickets.length >= MOST ? `The ${MOST} tickets with the most tokens.` : "",
    agents: "", tags: "A ticket with two tags is in both rows.",
    models: props.stats.has_finished_columns ? "The median is for finished tickets, and has only the tokens of this model." : "",
  })[by()];
  const missed = (u?: Unreported) => (u?.state === "unavailable" ? <span class="none" title="Lalia cannot read this session">not known</span> : <><Show when={u?.note}>{(note) => <small title={note()}>at least </small>}</Show><Amount n={u?.tokens?.total} /></>);

  return (
    <section class="tokens">
      <h2>Tokens</h2>
      <Show when={!empty()} fallback={<p class="fine">No tokens are reported here. An agent can report them with <code>lalia tokens report</code>.</p>}>
      <ul class="tiles">
        <Tile label="Input and output" n={props.tokens.sum.total}>{amount(props.tokens.sum.input)} input, {amount(props.tokens.sum.output)} output</Tile>
        <Tile label="Read again from the cache" n={props.tokens.sum.cached}>not in the other numbers</Tile>
        <Tile label="Without a ticket" n={props.tokens.no_ticket.total} />
        <Tile label="Divided between tickets" n={props.tokens.sum.divided} />
        <Tile label="Self-reported" n={props.tokens.sum.self_reported}>numbers that Lalia did not count</Tile>
        <Show when={!props.tagged}>
          <Tile label="Not reported" n={uncovered()}>
            <Show when={!failed()} fallback={<>It did not load. <button class="link" onClick={() => void count()}>Try again</button></>}>
              <Show when={missing()} fallback="Counting"><Show when={unread() || low()}>{blind() ? "Lalia cannot read these sessions" : low() ? "at least, because Lalia cannot read some sessions" : `without ${unread()} ${unread() === 1 ? "agent" : "agents"} that Lalia cannot read`}</Show></Show>
            </Show>
          </Tile>
        </Show>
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
      <Show when={!empty() || rows().length}><div class="wide"><table>
        <thead><tr>
          <th scope="col">{ONE[by()]}</th><th scope="col" class="drawn" aria-label="Share" /><th scope="col"><Show when={by() === "agents" && !props.tagged}><i class="key" /></Show>Tokens</th><Show when={by() === "agents" && !props.tagged}><th scope="col"><i class="key light" />Not reported</th></Show><th scope="col">Input</th><th scope="col">Output</th><th scope="col">From the cache</th>
          <Show when={by() === "models" && props.stats.has_finished_columns}><th scope="col">Finished tickets</th><th scope="col">Median for each</th></Show>
          <th scope="col">Divided</th><th scope="col">Self-reported</th>
        </tr></thead>
        <tbody><For each={rows().slice(0, whole() ? undefined : ROWS)} fallback={<tr><td colSpan={10} class="fine">Nothing is reported.</td></tr>}>{(r) => (
          <tr>
            <th scope="row">{r.name}<Show when={r.note}><small>{r.note}</small></Show></th>
            <td class="drawn"><span class="shares"><Show when={(r.tokens?.total ?? 0) > 0}><i style={{ width: part(r.tokens?.total) }} /></Show><Show when={r.missing?.tokens?.total}>{(n) => <i class="light" style={{ width: part(n()) }} />}</Show></span></td>
            <td><Amount n={r.tokens?.total} /></td><Show when={by() === "agents" && !props.tagged}><td>{missed(r.missing)}</td></Show><td><Amount n={r.tokens?.input} /></td><td><Amount n={r.tokens?.output} /></td><td><Amount n={r.tokens?.cached} /></td>
            <Show when={by() === "models" && props.stats.has_finished_columns}><td>{r.finished}</td><td><Amount n={r.median} /></td></Show>
            <td><Amount n={r.tokens?.divided} /></td><td><Amount n={r.tokens?.self_reported} /></td>
          </tr>
        )}</For></tbody>
      </table></div></Show>
      <Show when={rows().length > ROWS}><button class="link" onClick={() => setWhole(!whole())}>{whole() ? "Show fewer" : `Show all ${rows().length}`}</button></Show>
    </section>
  );
}

const Tile = (props: { label: string; n: number | undefined; children?: JSX.Element }) => <li><div><span>{props.label}</span><b><Amount n={props.n} /></b><Show when={props.children}><small>{props.children}</small></Show></div></li>;
