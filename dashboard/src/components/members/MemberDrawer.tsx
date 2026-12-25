import { useState, type FormEvent } from "react";
import { createUser, updateUser, type DashboardUser } from "../../api/projects";
import { Button } from "../../kit/free/button-clean";
import { TextField } from "../../kit/free/text-field-clean";
import { usePersonalWrite, type Tr } from "../common/personalData";
import { Drawer } from "../common/overlay/Drawer";
import { USERS_KEY } from "../projects/projectQueries";
import { MemberAvatar } from "./MemberAvatar";

const NEW_COLOR = "#4b5bd6";

function refusalText(reason: string | null, tr: Tr): string {
  switch (reason) {
    case "user_revision_conflict": return tr("그사이 다른 곳에서 이 멤버가 바뀌었어요. 다시 누르면 지금 내용을 기준으로 저장해요.", "This member changed elsewhere. Press again to apply your change to the current version.");
    case "discord_user_exists": return tr("이미 등록된 Discord 사용자예요.", "This Discord user is already a member.");
    case "discord_user_id_invalid": return tr("Discord 사용자 ID를 다시 확인해 주세요.", "Check the Discord user ID.");
    case "name_invalid": return tr("이름은 80자까지 쓸 수 있어요.", "A name can have up to 80 characters.");
    case "color_invalid": return tr("색을 다시 골라 주세요.", "Choose the color again.");
    case "user_not_found": return tr("이 멤버를 찾을 수 없어요.", "This member was not found.");
    case "owner_required": return tr("소유자의 기기에서만 멤버를 추가하고 고칠 수 있어요.", "Only the owner's devices can add or edit members.");
    default: return tr("저장하지 못했어요. 잠시 뒤 다시 눌러 주세요.", "Could not save. Please try again shortly.");
  }
}

function MemberForm({ user, tr, onDone }: { user?: DashboardUser; tr: Tr; onDone: () => void }) {
  const [initial] = useState({ name: user?.name ?? "", color: user?.color ?? NEW_COLOR, revision: user?.revision ?? 0 });
  const [name, setName] = useState(initial.name);
  const [color, setColor] = useState(initial.color);
  const [discordId, setDiscordId] = useState("");
  const [revision, setRevision] = useState(initial.revision);
  const { send, busy, refused, dialog } = usePersonalWrite({ queryKey: USERS_KEY, tr, onDone });
  const trimmed = name.trim();
  const discord_user_id = discordId.trim();
  const change = { ...(trimmed !== initial.name && { name: trimmed }), ...(color !== initial.color && { color }) };
  const ready = Boolean(trimmed) && (user ? Object.keys(change).length > 0 : /^\d+$/.test(discord_user_id));

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!ready || busy) return;
    if (!user) {
      send(() => createUser({ name: trimmed, color, discord_user_id }));
      return;
    }
    const base = refused?.reason === "user_revision_conflict" ? user.revision : revision;
    setRevision(base);
    send(() => updateUser(user.id, base, change));
  };

  return (
    <form data-testid="member-form" onSubmit={submit} className="grid min-w-0 gap-4">
      <TextField label={tr("이름", "Name")} value={name} maxLength={80} disabled={busy} onChange={(event) => setName(event.target.value)} autoFocus={!user} />
      <div className="flex min-w-0 items-end gap-3">
        <TextField type="color" className="w-24" label={tr("색", "Color")} value={color} disabled={busy} onChange={(event) => setColor(event.target.value)} />
        <MemberAvatar name={trimmed} color={color} />
      </div>
      {user ? null : (
        <TextField
          label={tr("Discord 사용자 ID", "Discord user ID")}
          inputMode="numeric"
          value={discordId}
          disabled={busy}
          hint={tr("Discord 설정에서 개발자 모드를 켠 뒤 그 사람의 프로필 메뉴에서 '사용자 ID 복사'를 누르면 나오는 숫자예요.", "Turn on Developer Mode in Discord, then choose “Copy User ID” from that person's profile menu.")}
          onChange={(event) => setDiscordId(event.target.value)}
        />
      )}
      {refused ? <p role="alert" className="m-0 text-[13px] leading-5 text-[var(--err-fg)]">{refusalText(refused.reason, tr)}</p> : null}
      <div className="flex flex-wrap gap-2">
        <Button type="submit" size="lg" loading={busy} disabled={!ready}>{tr("저장", "Save")}</Button>
        <Button variant="ghost" size="lg" disabled={busy} onClick={onDone}>{tr("취소", "Cancel")}</Button>
      </div>
      {dialog}
    </form>
  );
}

export function MemberDrawer({ user, adding, tr, onClose }: { user?: DashboardUser; adding: boolean; tr: Tr; onClose: () => void }) {
  const title = user ? tr("멤버 수정", "Edit member") : tr("멤버 추가", "Add a member");
  return (
    <Drawer open={Boolean(user) || adding} onClose={onClose} title={title} ariaLabel={title} width="min(480px, 100vw)">
      <MemberForm key={user?.id ?? "new"} user={user} tr={tr} onDone={onClose} />
    </Drawer>
  );
}
