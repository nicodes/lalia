/** The permanent addresses in Lalia. The last ID decides; the name or ID before it is there for the reader. */
export const toMessage = (channel: string, id: number) => `/c/${channel}/${id}`;
export const toComment = (ticket: number, id: number) => `/t/${ticket}/${id}`;

export function directId(hash: string) {
  const id = Number(/^#direct-(\d+)$/.exec(hash)?.[1]);
  if (Number.isSafeInteger(id) && id > 0) return id;
}

const LOOPBACK = new Set(["127.0.0.1", "localhost", "[::1]"]);

/** What a link inside a text leads to, if it stays in this Lalia: its path here, and a short name for some. */
export function inside(href: string, origin: string): { path: string; label?: string } | undefined {
  let url: URL, here: URL;
  try {
    here = new URL(origin);
    url = new URL(href, here);
  } catch {
    return;
  }
  const same = url.hostname === here.hostname || (LOOPBACK.has(url.hostname) && LOOPBACK.has(here.hostname));
  if (!same || url.port !== here.port || url.protocol !== here.protocol || url.username || url.password) return;
  if (!/^\/(?:$|[ctbad]\/|tickets$|search$)/.test(url.pathname)) return;

  const [, kind, place, id = url.searchParams.get("m") ?? undefined, more] = url.pathname.split("/");
  const path = url.pathname + url.search;
  if (more !== undefined || (id !== undefined && !/^\d+$/.test(id))) return { path };
  if (kind === "c" && /^[\w-]+$/.test(place!)) return { path: id ? toMessage(place!, +id) : path, label: `#${place}${id ? `, message ${id}` : ""}` };
  if (kind === "t" && /^\d+$/.test(place!)) return { path, label: `#${place}${id ? `, comment ${id}` : ""}` };
  if (kind === "d" && directId(url.hash)) return { path: path + url.hash };
  return { path };
}
