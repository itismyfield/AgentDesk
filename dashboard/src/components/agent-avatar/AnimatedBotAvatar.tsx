import { useEffect, useEffectEvent, useLayoutEffect, useRef } from "react";
import type { AvatarState } from "open-bot-avatar";
import { mountAvatar, type MountedAvatar } from "open-bot-avatar/dom";
import type { BotAvatar } from "./botAvatar";

export default function AnimatedBotAvatar({
  avatar: { definition, color, eyeColor },
  state,
  size,
  followPointer,
}: {
  avatar: BotAvatar;
  state: AvatarState;
  size: number;
  followPointer: boolean;
}) {
  const host = useRef<HTMLSpanElement>(null);
  const avatar = useRef<MountedAvatar | null>(null);

  const mount = useEffectEvent((element: HTMLSpanElement) =>
    mountAvatar(element, { definition, color, eyeColor, state, followPointer, label: "" }),
  );

  useLayoutEffect(() => {
    if (!host.current) return;
    const mounted = mount(host.current);
    avatar.current = mounted;
    return () => {
      mounted.destroy();
      avatar.current = null;
    };
  }, []);

  useEffect(() => {
    avatar.current?.update({ definition, color, eyeColor, state, followPointer });
  }, [definition, color, eyeColor, state, followPointer]);

  return <span ref={host} aria-hidden className="block" style={{ width: size, height: size }} />;
}
