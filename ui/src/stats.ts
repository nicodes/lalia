/** The numbers of a board, as `board.stats` gives them, and how to write them. */
export interface Count { count: number; tickets: number; key: string }
export interface Duration { tickets: number; samples: number; median_seconds: number | null; p90_seconds: number | null; max_seconds: number | null; key: string }
export interface Summary { created: Count; finished: Count | null; open: Count; rework_tickets: Count; creation_to_finished: Duration | null; work_start_to_finished: Duration | null }
export interface Bucket { since: string; until: string; created: Count; finished: Count | null; open: Count; columns: { column_key: string; occupancy: Count }[] }
export interface StatsColumn { key: string; id: number | null; name: string; position: number | null; finished: boolean | null; aliases: string[]; time_in_column: Duration; waiting: Duration }
export interface OpenTicket { id: number; column_key: string; created_at: string; entered_at: string; age_seconds: number; seconds_without_move: number }
export interface PeopleMetrics { finished: Count | null; open: Count; rework_tickets: Count; comments: Count; assignment_to_review: Duration | null; assignment_to_finished: Duration | null; review_request_to_response: Duration }
export interface Group { name: string; metrics: PeopleMetrics }
export interface Stats {
  board_id: number; board: string; since: string; until: string; has_finished_columns: boolean; min_trend_tickets: number; work_start: "first_assignment" | "column_entry";
  work_column_id: number | null; review_column_id: number | null; ticket_count: number; unmapped_columns: string[]; summary: Summary;
  bucket: "day" | "week" | "month" | "year"; series: Bucket[]; columns: StatsColumn[]; bottleneck_column_key: string | null; oldest_open: OpenTicket[]; longest_without_move: OpenTicket[];
  agents: { username: string; model: string | null; role: string | null; metrics: PeopleMetrics }[]; models: Group[]; roles: Group[];
  tags: { name: string; summary: Summary; columns: { column_key: string; time_in_column: Duration }[] }[];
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

/** Round marks for an axis of whole tickets, from 0 to at least `max`. */
export function marks(max: number, most = 4): number[] {
  const step = [1, 2, 5].flatMap((n) => [n, n * 10, n * 100, n * 1000, n * 10000]).sort((a, b) => a - b).find((n) => max / n <= most) ?? Math.ceil(max / most);
  return Array.from({ length: Math.max(1, Math.ceil(max / step)) + 1 }, (_, i) => i * step);
}

export const tickets = (n: number) => `${n} ${n === 1 ? "ticket" : "tickets"}`;

/** What a period of the chart is called. Periods are in UTC. */
export function period(bucket: Pick<Bucket, "since">, unit: Stats["bucket"]): string {
  const options: Intl.DateTimeFormatOptions = unit === "year" ? { year: "numeric" } : unit === "month" ? { month: "short", year: "numeric" } : { day: "numeric", month: "short" };
  return new Date(bucket.since).toLocaleDateString([], { ...options, timeZone: "UTC" });
}
