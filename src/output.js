// Coalesce rapid changes without allowing an old response to mask a newer write.
export function displayQueue(invoke, report) {
  let seq = Date.now() * 1000,
    applied = '',
    pending = null,
    running = null,
    latest = '';
  async function drain() {
    while (pending) {
      const request = pending;
      pending = null;
      if (applied === request.key) continue;
      applied = '';
      latest = request.key;
      try {
        const result = await invoke(request.command, { ...request.args, seq: ++seq });
        if (result?.stale) continue;
        if (result?.applied) applied = request.key;
        report(result);
      } catch {
        report(null);
      }
    }
  }
  return {
    set(k, brightness, enabled) {
      const args = enabled ? { kelvin: Math.round(k), brightness, effect: 'curve' } : {};
      const key = JSON.stringify(args);
      pending = { key, args, command: enabled ? 'apply_display_gamma' : 'restore_display_gamma' };
      if (!running)
        running = drain().finally(() => {
          running = null;
          if (pending) this.flush();
        });
      return running;
    },
    async flush() {
      while (running || pending) {
        if (!running)
          running = drain().finally(() => {
            running = null;
          });
        await running;
      }
    },
    status({ seq: id, result }) {
      if (id !== seq || !result) return;
      applied = result.applied ? latest : '';
      report(result);
    },
  };
}
export function scheduleWriter(invoke, onError) {
  let saved = '',
    pending = '',
    running;
  async function drain() {
    while (pending) {
      const json = pending;
      pending = '';
      if (saved === json) continue;
      try {
        await invoke('set_schedule', { config: JSON.parse(json) });
        saved = json;
      } catch {
        saved = '';
        onError();
      }
    }
  }
  return async (config) => {
    pending = JSON.stringify(config);
    while (pending || running) {
      if (!running)
        running = drain().finally(() => {
          running = null;
        });
      await running;
    }
  };
}
