export function pollWhileVisible(run: () => void, intervalMs: number): () => void {
  let last = Date.now();
  let timer = 0;
  const tick = () => {
    if (document.hidden) return;
    last = Date.now();
    run();
  };
  const start = () => {
    window.clearInterval(timer);
    timer = window.setInterval(tick, intervalMs);
  };
  const onVisible = () => {
    if (document.hidden || Date.now() - last < intervalMs) return;
    tick();
    start();
  };
  start();
  document.addEventListener("visibilitychange", onVisible);
  return () => {
    window.clearInterval(timer);
    document.removeEventListener("visibilitychange", onVisible);
  };
}
