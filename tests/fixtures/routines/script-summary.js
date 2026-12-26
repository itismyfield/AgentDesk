agentdesk.routines.register({
  name: "script-only-summary",
  metadata: { description: "실행할 때마다 스크립트 경로와 실행 번호를 기록해요." },
  tick(ctx) {
    return {
      action: "complete",
      result: {
        scriptRef: ctx.routine.script_ref,
        runId: ctx.run.id,
      },
      lastResult: "script summary complete",
    };
  },
});
