/** Analytics from `board.stats` and `board.stats-all`, and how to write the numbers. */
export interface Count { count: number; tickets: number; key: string }
export interface Duration { tickets: number; samples: number; median_seconds: number | null; p90_seconds: number | null; max_seconds: number | null; key: string }
export interface Summary { created: Count; finished: Count | null; open: Count; rework_tickets: Count; creation_to_finished: Duration | null; work_start_to_finished: Duration | null }
/** `total` is new input plus output. `cached` was read again and is not in it. The last two are parts of `total`. */
export interface TokenSum { total: number; input: number; output: number; cached: number; self_reported: number; divided: number }
export interface TokenStats {
  sum: TokenSum; no_ticket: TokenSum; tickets: { id: number; title: string; tokens: TokenSum }[]; agents: { username: string; model: string | null; tokens: TokenSum }[];
  models: { name: string; tokens: TokenSum; finished_tickets: number; median_per_finished_ticket: number | null }[]; tags: { name: string; tokens: TokenSum }[];
}
/** What no report covers. `tokens` is null if Lalia cannot read the session, and `note` says why the number is too low. */
export interface Unreported { username: string; model: string | null; state: "ok" | "unavailable"; tokens: Pick<TokenSum, "total" | "input" | "output" | "cached"> | null; note?: string | null }
export interface Unattributed {
  scope: "board_participants" | "portfolio_participants";
  since: string | null;
  until: string;
  agents: Unreported[];
}
export interface Bucket { since: string; until: string; tokens?: number; created: Count; finished: Count | null; open: Count; rework_tickets?: Count; columns: { column_key: string; occupancy: Count }[] }
export interface StatsColumn { key: string; id: number | null; board_id?: number; name: string; position: number | null; finished: boolean | null; aliases: string[]; time_in_column: Duration; waiting: Duration }
export interface BoardStatsRow { id: number; name: string; archived_at: string | null; ticket_count: number; summary: Summary; tokens: TokenSum }
export interface OpenTicket { id: number; column_key: string; created_at: string; entered_at: string; age_seconds: number; seconds_without_move: number }
export interface PeopleMetrics { finished: Count | null; open: Count; rework_tickets: Count; comments: Count; assignment_to_review: Duration | null; assignment_to_finished: Duration | null; review_request_to_response: Duration }
export interface Group { name: string; metrics: PeopleMetrics }
export type Interval = "hour" | "day" | "week" | "month";
export interface Stats {
  board_id: number | null; board: string; since: string; until: string; has_finished_columns: boolean; min_trend_tickets: number; work_start: "first_assignment" | "column_entry";
  work_column_id: number | null; review_column_id: number | null; ticket_count: number; unmapped_columns: string[]; summary: Summary;
  bucket: Interval | "year"; timezone: string; series: Bucket[]; columns: StatsColumn[]; bottleneck_column_key: string | null; oldest_open: OpenTicket[]; longest_without_move: OpenTicket[];
  agents: { username: string; model: string | null; role: string | null; metrics: PeopleMetrics }[]; models: Group[]; roles: Group[];
  tokens?: TokenStats;
  tags: { name: string; summary: Summary; columns: { column_key: string; time_in_column: Duration }[] }[];
  archive_scope?: "active_and_archived";
  boards?: BoardStatsRow[];
}

/** Keep the filters shared by both analytics scopes. Column choices belong to one board. */
export function analyticsHref(path: string, search: string): string {
  const filters = new URLSearchParams(search);
  for (const key of [...filters.keys()]) {
    if (!["days", "each", "agents", "models", "tags"].includes(key)) filters.delete(key);
  }
  return filters.size ? `${path}?${filters}` : path;
}

const [MINUTE, HOUR, DAY] = [60, 3600, 86400];
/** A length of time in one unit, with a digit after the point only where it says something. */
export function span(seconds: number | null | undefined): string {
  if (seconds == null) return "–";
  const write = (n: number, unit: string) => `${n < 9.95 ? n.toFixed(1).replace(/\.0$/, "") : Math.round(n)} ${unit}`;
  if (seconds < 59.5) return `${Math.round(seconds)} s`;
  if (seconds < 59.5 * MINUTE) return `${Math.round(seconds / MINUTE)} min`;
  // From one day on in days, so that times beside each other are easy to compare.
  if (seconds < 23.95 * HOUR) return write(seconds / HOUR, "h");
  const days = write(seconds / DAY, "days");
  return days === "1 days" ? "1 day" : days;
}

const COMPACT = new Intl.NumberFormat([], { notation: "compact", maximumSignificantDigits: 3 });
/** Tokens come in millions, and nobody compares their last digits. */
export const amount = (n: number) => COMPACT.format(n);

/** Round marks for an axis of whole numbers, from 0 to at least `max`. */
export function marks(max: number, most = 4): number[] {
  const step = Array.from({ length: 13 }, (_, power) => [1, 2, 5].map((n) => n * 10 ** power)).flat().find((n) => max / n <= most) ?? Math.ceil(max / most);
  return Array.from({ length: Math.max(1, Math.ceil(max / step)) + 1 }, (_, i) => i * step);
}

export const tickets = (n: number) => `${n} ${n === 1 ? "ticket" : "tickets"}`;

/** What each point of the chart is called, in the time zone that the points follow. */
export function periods(stats: Pick<Stats, "series" | "bucket" | "timezone">): string[] {
  const { bucket: unit, timezone: timeZone } = stats;
  if (unit === "hour") {
    // To the last minute, so that the hour before midnight stays on its day.
    const clock: Intl.DateTimeFormatOptions = { day: "numeric", month: "short", hour: "numeric", minute: "2-digit", timeZone };
    const name = (write: Intl.DateTimeFormat) => (b: Bucket) => write.formatRange(new Date(b.since), new Date(Date.parse(b.until) - 1));
    const names = stats.series.map(name(new Intl.DateTimeFormat([], clock)));
    // An hour comes twice when the clock goes back. Only the name of the zone tells the two apart.
    const exact = name(new Intl.DateTimeFormat([], { ...clock, timeZoneName: "short" }));
    return names.map((text, i) => (text === names[i - 1] || text === names[i + 1] ? exact(stats.series[i]!) : text));
  }
  const write = new Intl.DateTimeFormat([], { ...(unit === "year" ? { year: "numeric" } : unit === "month" ? { month: "short", year: "numeric" } : { day: "numeric", month: "short" }), timeZone });
  return stats.series.map((b) => write.format(new Date(b.since)));
}

export interface Mark { i: number; text: string; day?: boolean }
/** At most `most` marks for an axis of hours: round hours, and the date where a day begins. */
export function hourMarks(stats: Pick<Stats, "series" | "timezone">, most: number): Mark[] {
  const timeZone = stats.timezone;
  const clock = new Intl.DateTimeFormat("en-GB", { hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZone });
  const [date, time] = [new Intl.DateTimeFormat([], { day: "numeric", month: "short", timeZone }), new Intl.DateTimeFormat([], { hour: "numeric", timeZone })];
  const full = stats.series.flatMap(({ since }, i) => {
    const [hour, minute] = clock.format(new Date(since)).split(":").map(Number);
    return minute === 0 ? [{ i, since: new Date(since), hour: hour! }] : [];
  });
  const days = full.filter((h) => h.hour === 0);
  const chosen = [1, 2, 3, 6, 12].map((step) => full.filter((h) => h.hour % step === 0)).find((these) => these.length <= most)
    ?? days.filter((_, n) => n % Math.ceil(days.length / Math.max(1, most)) === 0);
  return chosen.map(({ i, since, hour }) => (hour === 0 ? { i, text: date.format(since), day: true } : { i, text: time.format(since) }));
}

const LENGTH: Record<Interval, number> = { hour: HOUR, day: DAY, week: 7 * DAY, month: 30 * DAY };
/** The intervals that say something about a time of this length. The daemon gives at most 200 points. */
export const intervals = (seconds: number) => (Object.keys(LENGTH) as Interval[]).filter((unit) => seconds >= 2 * LENGTH[unit] && seconds / LENGTH[unit] <= 195);
