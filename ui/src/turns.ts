/** Lets only a few jobs run at a time. The others wait for their turn. */
export function turns(limit: number) {
  const waiting: (() => void)[] = [];
  let running = 0;
  const next = () => { while (running < limit && waiting.length) { running++; waiting.shift()!(); } };

  /** `first` goes ahead of the queue. A job whose `signal` aborts before its turn never starts. */
  return <T>(job: () => Promise<T>, { first = false, signal }: { first?: boolean; signal?: AbortSignal } = {}) =>
    new Promise<T>((done, failed) => {
      const start = async () => {
        try {
          signal?.throwIfAborted();
          done(await job());
        } catch (e) {
          failed(e);
        } finally {
          running--;
          next();
        }
      };
      if (first) waiting.unshift(start);
      else waiting.push(start);
      next();
    });
}
