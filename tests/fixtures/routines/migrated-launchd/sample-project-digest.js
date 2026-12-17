agentdesk.routines.register({
  name: "sample-project-digest",
  metadata: {
    migrated_launchd: {
      entrypoint: "bin/sample-project-digest.sh",
    },
  },
  tick(ctx) {
    return {
      action: "agent",
      prompt: `Build sample project digest for ${ctx.now}.`,
      checkpoint: {
        runId: ctx.run.id,
      },
      lastResult: "daily briefing dispatched",
    };
  },
});
