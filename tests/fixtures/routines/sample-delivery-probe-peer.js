agentdesk.routines.register({
  name: "sample-delivery-probe-peer",
  tick(ctx) {
    const checkpoint = Object.assign({}, ctx.checkpoint || {});
    const triggerDate = checkpoint.plan?.date || String(ctx.now).slice(0, 10);
    delete checkpoint.checkpointAfterDelivery;
    checkpoint.checkpointAfterDelivery = {
      ...checkpoint,
      lastTriggeredDate: triggerDate,
      routineId: ctx.routine.id,
    };
    return {
      action: "agent",
      dmUserId: "000000000000847602",
      prompt: "Send a sample follow-up.",
      checkpoint,
      lastResult: "sample follow-up pending delivery",
    };
  },
});
