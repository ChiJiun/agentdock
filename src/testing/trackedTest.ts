const { setTimeout, clearTimeout } = globalThis;

let running: Promise<unknown> = Promise.resolve();

export const trackTest = (fn: () => unknown) => (): Promise<void> => {
  const current = (async () => { await fn(); })();
  running = current;
  return current;
};

// Vitest does not stop a test that timed out. Its open act() would overlap the next test's and fail the rest of the file (#259).
// The limit stays under Vitest's 10 s hookTimeout so the caller's cleanup still runs when the test never ends.
export async function trackedTestSettled(limitMs = 8_000): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const limit = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error(`The previous test is still running ${limitMs}ms after cleanup started; later failures in this file may only be a consequence.`)), limitMs);
  });
  try {
    await Promise.race([running.catch(() => undefined), limit]);
  } finally {
    clearTimeout(timer);
  }
}
