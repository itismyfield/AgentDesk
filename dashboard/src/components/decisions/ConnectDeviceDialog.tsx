import { ExternalLink } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { Pairing } from "../../api/decisions";
import { Button } from "../../kit/free/button-clean";
import { SectionLoading } from "../agent-manager/AgentInfoCardSections";
import { Modal } from "../common/overlay/Modal";
import { connectDevice, type ConnectEnd } from "./connectDevice";

type Tr = (ko: string, en: string) => string;

function endText(end: Exclude<ConnectEnd, "connected">, tr: Tr): string {
  switch (end) {
    case "rejected": return tr("Discord에서 연결을 거절했어요.", "The connection was rejected in Discord.");
    case "expired": return tr("시간이 지나 이 숫자는 더 쓸 수 없어요.", "This number has expired.");
    case "dm_failed": return tr("Discord DM을 보내지 못했어요.", "The Discord DM could not be sent.");
    case "limited": return tr("연결을 여러 번 시도해서 잠시 막혔어요. 10분 뒤에 다시 눌러 주세요.", "Too many attempts. Please try again in 10 minutes.");
    case "failed": return tr("연결을 시작하지 못했어요.", "The connection could not be started.");
  }
}

export function ConnectDeviceDialog({ tr, onClose, onConnected }: { tr: Tr; onClose: () => void; onConnected: () => void }) {
  const [attempt, setAttempt] = useState(0);
  const [pairing, setPairing] = useState<Pairing | null>(null);
  const [end, setEnd] = useState<Exclude<ConnectEnd, "connected"> | null>(null);
  const connected = useRef(onConnected);
  useEffect(() => { connected.current = onConnected; });

  useEffect(() => {
    const abort = new AbortController();
    const timer = setTimeout(async () => {
      const result = await connectDevice(setPairing, abort.signal);
      if (abort.signal.aborted) return;
      if (result === "connected") connected.current();
      else setEnd(result);
    }, 0);
    return () => { clearTimeout(timer); abort.abort(); };
  }, [attempt]);

  const retry = () => {
    setPairing(null);
    setEnd(null);
    setAttempt((count) => count + 1);
  };

  return (
    <Modal open onClose={onClose} title={tr("이 기기 연결", "Connect this device")} size="sm">
      <div data-testid="connect-device" className="grid gap-4 text-[13.5px] leading-5 [word-break:keep-all]">
        {end ? (
          <>
            <p role="alert" className="m-0">{endText(end, tr)}</p>
            <Button className="justify-self-start" onClick={retry}>{tr("다시 연결하기", "Try again")}</Button>
          </>
        ) : pairing ? (
          <>
            <p className="m-0">{tr("Discord DM에 온 숫자가 아래와 같으면 DM의 '이 기기 연결'을 눌러 주세요.", "If the number in your Discord DM matches the one below, press “이 기기 연결” in the DM.")}</p>
            <p data-testid="connect-code" className="m-0 text-center font-display text-[44px] leading-[56px] font-semibold tracking-[0.04em] tabular-nums">{pairing.display_code}</p>
            <p role="status" className="m-0 text-xs leading-4 text-[var(--fg-muted)]">
              {pairing.dm_state === "sent"
                ? tr("누르면 고른 답이 이어서 전달돼요. 이 기기에서는 한 번만 하면 돼요.", "Your answer is sent right after that. You only do this once per device.")
                : tr("DM을 보내고 있어요.", "Sending the DM.")}
            </p>
            <a
              href="https://discord.com/channels/@me"
              target="_blank"
              rel="noopener noreferrer"
              className="inline-flex min-h-11 items-center gap-1.5 justify-self-start text-[13px] font-medium text-[var(--accent-fg)] hover:underline"
            >
              {tr("Discord DM 열기", "Open Discord DMs")}
              <ExternalLink size={13} aria-hidden />
            </a>
          </>
        ) : <SectionLoading label={tr("연결할 숫자를 받는 중", "Getting the number")} />}
      </div>
    </Modal>
  );
}
