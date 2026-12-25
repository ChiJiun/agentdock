import { afterEach, describe, expect, it } from 'vitest';
import { trackTest, trackedTestSettled } from './trackedTest';

const sleep = (ms: number) => new Promise(r => setTimeout(r, ms));

describe('a test that times out', () => {
  const log: string[] = [];
  afterEach(async () => {
    await trackedTestSettled();
    log.push('cleanup');
  });

  it.fails('keeps_running_past_its_timeout', trackTest(async () => {
    await sleep(200);
    log.push('end of the late test');
  }), 20);

  it('has_ended_before_cleanup_and_the_next_test', trackTest(() => {
    expect(log).toEqual(['end of the late test', 'cleanup']);
  }));
});

describe('trackedTestSettled', () => {
  it('gives_up_with_a_clear_error_when_the_test_never_ends', async () => {
    void trackTest(() => new Promise(() => undefined))();
    await expect(trackedTestSettled(20)).rejects.toThrow('still running 20ms after cleanup started');
  });

  it('leaves_a_failure_to_the_test_that_failed', async () => {
    const failed = trackTest(async () => { throw new Error('boom'); })();
    await expect(failed).rejects.toThrow('boom');
    await expect(trackedTestSettled()).resolves.toBeUndefined();
  });
});
