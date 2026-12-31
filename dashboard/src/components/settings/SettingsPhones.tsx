import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { refusalReason } from "../../api/decisions";
import { listPhones, revokePhone, type Phone } from "../../api/phones";
import { Cap } from "../common/KitPrimitives";
import { useDeviceConnection, type Tr } from "../common/personalData";
import { SettingsAction, SettingsNotice } from "./SettingsPrimitives";

export const PHONES_KEY = ["mobile-devices"] as const;

function PhoneRow({ phone, isKo, tr }: { phone: Phone; isKo: boolean; tr: Tr }) {
  const client = useQueryClient();
  const [asked, setAsked] = useState(false);
  const revoke = useMutation({
    networkMode: "always",
    mutationFn: () => revokePhone(phone.device_id),
    onSuccess: async () => {
      await client.cancelQueries({ queryKey: PHONES_KEY });
      client.setQueryData<Phone[] | null>(PHONES_KEY, (phones) => phones?.filter((item) => item.device_id !== phone.device_id));
    },
    onSettled: async (_, error) => {
      if (refusalReason(error) === "user_session_required") {
        await client.cancelQueries({ queryKey: PHONES_KEY });
        client.setQueryData(PHONES_KEY, null);
        return;
      }
      await client.invalidateQueries({ queryKey: PHONES_KEY });
    },
  });
  const since = new Date(phone.connected_at).toLocaleString(isKo ? "ko-KR" : "en-US", { dateStyle: "medium", timeStyle: "short" });
  return (
    <li className="flex min-w-0 items-center gap-6">
      <div className="min-w-0 flex-1">
        <div className="truncate text-[13.5px] leading-5 text-[var(--fg)]">{phone.name}</div>
        <Cap className="mt-0.5 block">{tr(`${since} 연결`, `Connected ${since}`)} · {phone.device_id.slice(-8)}</Cap>
        {revoke.isError ? (
          <SettingsNotice tone="err" role="alert">{tr("해제하지 못했어요. 다시 해 주세요.", "Could not disconnect it. Try again.")}</SettingsNotice>
        ) : null}
      </div>
      <SettingsAction disabled={revoke.isPending} onClick={() => (asked ? revoke.mutate() : setAsked(true))}>
        {asked ? tr("한 번 더 눌러 해제", "Press again to disconnect") : tr("해제", "Disconnect")}
      </SettingsAction>
    </li>
  );
}

export function SettingsPhones({ isKo, tr }: { isKo: boolean; tr: Tr }) {
  const client = useQueryClient();
  const { connect, dialog } = useDeviceConnection(tr);
  const phones = useQuery({
    queryKey: PHONES_KEY,
    queryFn: async ({ signal }) => {
      try {
        return await listPhones(signal);
      } catch (error) {
        if (refusalReason(error) === "user_session_required") return null;
        throw error;
      }
    },
    refetchOnWindowFocus: true,
    retry: false,
  });
  const locked = phones.data === null;
  return (
    <section aria-label={tr("연결된 폰", "Connected phones")} className="flex min-w-0 flex-col gap-3">
      <div className="text-[13.5px] leading-5 font-medium text-[var(--fg)]">{tr("연결된 폰", "Connected phones")}</div>
      {phones.data?.length ? (
        <ul className="flex min-w-0 flex-col gap-3">
          {phones.data.map((phone) => <PhoneRow key={phone.device_id} phone={phone} isKo={isKo} tr={tr} />)}
        </ul>
      ) : null}
      {phones.isSuccess && !phones.isFetching && phones.data?.length === 0 ? <Cap>{tr("연결된 폰이 없어요.", "No phones are connected.")}</Cap> : null}
      {locked ? (
        <SettingsAction
          className="self-start"
          onClick={() => connect({
            followUp: tr("누르면 연결된 폰이 여기에 보여요.", "Your connected phones appear here right after that."),
            then: () => void client.invalidateQueries({ queryKey: PHONES_KEY }),
          })}
        >
          {tr("이 화면을 연결해 보기", "Connect this screen to see them")}
        </SettingsAction>
      ) : phones.isError ? (
        <SettingsNotice tone="err" role="alert">{tr("폰 목록을 불러오지 못했어요.", "Could not load the phones.")}</SettingsNotice>
      ) : null}
      {dialog}
    </section>
  );
}
