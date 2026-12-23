/** Small charts of tickets over time, drawn as plain SVG. */
import { createMemo, createSignal, createUniqueId, For, onCleanup, onMount, Show } from "solid-js";
import { marks, type Mark } from "./stats";

export interface Series { name: string; values: number[]; /** Filled bars, or a line with a light area. */ as: "bars" | "area"; second?: boolean }

const [RIGHT, TOP, BOTTOM] = [6, 8, 20];

/**
 * Series over the same periods. The pointer, a finger or the arrow keys choose a period, and
 * `at` and `onAt` let several charts of one page choose the same one.
 */
export function TimeChart(props: { label: string; periods: string[]; series: Series[]; height: number; max?: number; at?: number; onAt: (at?: number) => void; small?: boolean; /** How to write a value. */ write?: (value: number) => string; /** Marks for the time axis, at most as many as given. Without it, the names of periods. */ marks?: (most: number) => Mark[] }) {
  /** Room for the values of the axis. "1.25M" needs more than "100". */
  const LEFT = props.write ? 42 : 30;
  const [width, setWidth] = createSignal(0);
  /** The pointer or the keyboard is in this chart, so its numbers are shown here. */
  const [here, setHere] = createSignal(false);
  const id = createUniqueId();
  let box!: HTMLDivElement;
  onMount(() => {
    const size = new ResizeObserver(([e]) => setWidth(Math.floor(e!.contentRect.width)));
    size.observe(box);
    onCleanup(() => size.disconnect());
  });
  const write = (value: number) => props.write?.(value) ?? value.toLocaleString();
  const axis = createMemo(() => marks(Math.max(props.max ?? 0, ...props.series.flatMap((s) => s.values)), props.small ? 3 : 4));
  const plot = () => ({ w: Math.max(0, width() - LEFT - RIGHT), h: props.height - TOP - BOTTOM });
  const step = () => plot().w / Math.max(1, props.periods.length);
  const x = (i: number) => LEFT + step() * (i + 0.5);
  const y = (value: number) => TOP + plot().h * (1 - value / axis().at(-1)!);
  /** As many dates as fit beside each other, always with the first. */
  const dates = createMemo((): Mark[] => {
    const fit = Math.max(1, Math.floor(plot().w / 74));
    if (props.marks) return props.marks(fit);
    const every = Math.max(1, Math.ceil(props.periods.length / fit));
    return props.periods.map((text, i) => ({ text, i })).filter(({ i }) => i % every === 0 && LEFT + step() * i + 44 < width());
  });
  const bars = () => props.series.filter((s) => s.as === "bars");
  const gap = () => Math.min(2, step() * 0.1);
  const thick = () => Math.max(0.6, Math.min(12, (step() * 0.72 - gap() * (bars().length - 1)) / Math.max(1, bars().length)));
  const bar = (left: number, value: number) => {
    const [top, w] = [y(value), thick()], r = Math.min(3, w / 2, y(0) - top);
    return `M${left} ${y(0)}V${top + r}q0 ${-r} ${r} ${-r}h${w - 2 * r}q${r} 0 ${r} ${r}V${y(0)}Z`;
  };
  const line = (values: number[]) => values.map((v, i) => `${i ? "L" : "M"}${x(i)} ${y(v)}`).join("");
  const choose = (e: PointerEvent) => {
    const i = Math.floor((e.clientX - box.getBoundingClientRect().left - LEFT) / step());
    setHere(true);
    props.onAt(i >= 0 && i < props.periods.length ? i : undefined);
  };
  const keys = (e: KeyboardEvent) => {
    const last = props.periods.length - 1;
    const to = { ArrowLeft: Math.max(0, (props.at ?? last + 1) - 1), ArrowRight: Math.min(last, (props.at ?? -1) + 1), Home: 0, End: last }[e.key];
    if (e.key === "Escape") props.onAt(undefined);
    else if (to !== undefined) props.onAt(to);
    else return;
    e.preventDefault();
  };
  const leave = () => { setHere(false); props.onAt(undefined); };
  const said = (i: number) => `${props.periods[i]}: ${props.series.map((s) => `${s.name} ${write(s.values[i]!)}`).join(", ")}`;

  return (
    <div class="chart" ref={box} style={{ height: `${props.height}px` }}>
      <svg width={width()} height={props.height} role="slider" aria-label={props.label} aria-describedby={id} tabIndex={0} aria-valuemin={0} aria-valuemax={props.periods.length - 1} aria-valuenow={props.at ?? props.periods.length - 1} aria-valuetext={said(props.at ?? props.periods.length - 1)}
        onPointerMove={choose} onPointerDown={choose} onPointerLeave={(e) => e.pointerType === "mouse" && leave()} onKeyDown={(e) => { setHere(true); keys(e); }} onBlur={leave}>
        <For each={axis()}>{(value) => <><line class="grid" x1={LEFT} x2={width() - RIGHT} y1={y(value)} y2={y(value)} /><text class="tick" x={LEFT - 6} y={y(value)} dy="0.32em" text-anchor="end">{write(value)}</text></>}</For>
        <For each={dates()}>{(d) => <><Show when={d.day || (props.marks && LEFT + step() * d.i + 44 < width())}><line class={d.day ? "grid" : "grid notch"} x1={LEFT + step() * d.i} x2={LEFT + step() * d.i} y1={d.day ? TOP : y(0)} y2={props.height - 5} /></Show><Show when={LEFT + step() * d.i + 44 < width()}><text class="tick" x={LEFT + step() * d.i + (props.marks ? 4 : 0)} y={props.height - 5}>{d.text}</text></Show></>}</For>
        <Show when={props.at !== undefined && props.at < props.periods.length}><rect class="chosen" x={LEFT + step() * props.at!} y={TOP} width={step()} height={plot().h} /></Show>
        <For each={props.series.filter((s) => s.as === "area")}>
          {(s) => (
            <g classList={{ second: s.second }}>
              <path class="area" d={`${line(s.values)}L${x(s.values.length - 1)} ${y(0)}L${x(0)} ${y(0)}Z`} />
              <path class="line" d={line(s.values)} />
              <Show when={props.at !== undefined && props.at < s.values.length}><circle class="point" cx={x(props.at!)} cy={y(s.values[props.at!]!)} r="4" /></Show>
            </g>
          )}
        </For>
        <For each={bars()}>{(s, n) => <g classList={{ second: s.second }}><For each={s.values}>{(v, i) => <Show when={v > 0}><path class="bar" d={bar(x(i()) - (thick() * bars().length + gap() * (bars().length - 1)) / 2 + n() * (thick() + gap()), v)} /></Show>}</For></g>}</For>
      </svg>
      <span id={id} class="hidden">Use the arrow keys to read each period.</span>
      <Show when={here() && props.at !== undefined && props.at < props.periods.length}>
        <div class="readout" aria-hidden="true" classList={{ left: x(props.at!) > width() / 2 }} style={{ left: `${x(props.at!)}px` }}>
          <small>{props.periods[props.at!]}</small>
          <For each={props.series}>{(s) => <span><i classList={{ second: s.second }} /><b>{write(s.values[props.at!]!)}</b> {s.name}</span>}</For>
        </div>
      </Show>
    </div>
  );
}

/** The median as a bar, and how far nine of ten reach as a thin line. */
export const Spread = (props: { median: number | null; most: number | null; scale: number }) => {
  const part = (n: number | null) => `${Math.min(100, ((n ?? 0) / (props.scale || 1)) * 100)}%`;
  return <span class="spread" aria-hidden="true"><i class="reach" style={{ width: part(props.most) }} /><i class="median" style={{ width: part(props.median) }} /></span>;
};
