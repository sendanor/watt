// The trusted supervisor owns the Job ID and worker. Stop must confirm that
// the worker and any descendants have been terminated and reaped.
export function nativeJob(jobId, stopAndReap, canPublish) {
  if (typeof stopAndReap !== "function") throw Error("Missing native job supervisor");
  const controller = new AbortController();
  const completed = Promise.withResolvers();
  let terminal;

  function finish(status, detail = {}) {
    terminal ??= Object.freeze({ jobId, status, ...detail });
    // The registry retains receipts. Drop worker handles and response buffers.
    stopAndReap = canPublish = undefined;
    completed.resolve(terminal);
  }

  // Only the first stop owns the reason. Abort publication immediately,
  // then wait for the direct owner to confirm process and pipe teardown.
  function stop(reason) {
    if (!terminal && !controller.signal.aborted) {
      controller.abort();
      Promise.resolve().then(() => stopAndReap(jobId)).catch(() => false).then(reaped => {
        if (reaped !== true) finish("failed", { reason: "teardown_unconfirmed" });
        else if (reason) finish("failed", { reason });
        else finish("cancelled");
      });
    }
    return completed.promise;
  }

  return {
    signal: controller.signal,
    result: completed.promise,
    status() {
      return terminal ?? { jobId, status: controller.signal.aborted ? "cancelling" : "pending" };
    },
    cancel: () => stop(),
    fail: reason => stop(reason || "native_failed"),
    completeResult(revision, output) {
      if (terminal || controller.signal.aborted) return completed.promise;
      if (canPublish?.() !== true || typeof output !== "string") throw Error("Native result is not ready");
      if (!controller.signal.aborted) finish("succeeded", { revision, output });
      return completed.promise;
    },

    // Use this only for the shared workspace commit batch after the
    // supervisor has reaped a successful worker and checked its output.
    // The first SQL result is the guarded one-row workspace head update.
    publishWorkspace(revision, transact, authorize) {
      controller.signal.throwIfAborted();
      if (terminal) throw Error("Native job already finished");
      if (canPublish?.() !== true) throw Error("Native result is not ready");
      authorize?.();
      controller.signal.throwIfAborted();
      try {
        const batch = transact();
        if (batch[0].meta.changes === 1) finish("succeeded", { revision: revision + 1 });
        else finish("failed", { reason: "stale_workspace" });
        return batch;
      } catch (error) {
        finish("failed", { reason: "workspace_write_failed" });
        throw error;
      }
    },
  };
}
