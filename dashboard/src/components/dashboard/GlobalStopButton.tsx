import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { ApiRequestError, request } from "../../api/httpClient";
import { Button } from "../../kit/free/button-clean";
import { AlertDialog } from "../../kit/free/dialog-clean";
import { Cap } from "../common/KitPrimitives";
import { useToast } from "../common/overlay/ToastProvider";
import type { TFunction } from "./model";

const QUERY_KEY = ["global-stop"];
const markResponse = z.object({
  global_stop: z.object({ stopped_at: z.string(), reason: z.string().nullable() }).nullable(),
});

async function readMark() {
  const data = await request("/api/automations", { suppressErrorToast: true }, markResponse);
  return data.global_stop;
}

async function writeMark(action: "stop" | "resume") {
  const body = JSON.stringify({ action, scope: "all" });
  const data = await request("/api/automations/control", { method: "POST", body, maxRetries: 0, suppressErrorToast: true }, markResponse);
  return data.global_stop;
}

export function GlobalStopButton({ t, localeTag }: { t: TFunction; localeTag: string }) {
  const toast = useToast();
  const queries = useQueryClient();
  const mark = useQuery({ queryKey: QUERY_KEY, queryFn: readMark, refetchInterval: 60_000, retry: false });
  const change = useMutation({
    mutationFn: writeMark,
    onSuccess: async (next) => {
      await queries.cancelQueries({ queryKey: QUERY_KEY });
      queries.setQueryData(QUERY_KEY, next);
    },
    onError: (error) => toast.show({
      variant: "error",
      message: error instanceof ApiRequestError && error.status === 403
        ? t({ ko: "이 서버의 컴퓨터에서 열거나 서버 토큰으로 로그인해야 바꿀 수 있어요.", en: "Open the dashboard on the server's computer or sign in with the server token.", ja: "サーバーのコンピューターで開くか、サーバートークンでログインしてください。", zh: "请在服务器所在的电脑上打开，或使用服务器令牌登录。" })
        : t({ ko: `전체 멈춤을 바꾸지 못했어요: ${error.message}`, en: `Could not change the global stop: ${error.message}`, ja: `全体停止を変更できませんでした: ${error.message}`, zh: `无法更改全部停止: ${error.message}` }),
    }),
  });
  if (mark.data === undefined) return null;

  const stop = t({ ko: "전체 멈춤", en: "Stop everything", ja: "すべて停止", zh: "全部停止" });
  if (mark.data) {
    const since = new Date(mark.data.stopped_at).toLocaleString(localeTag, { dateStyle: "short", timeStyle: "short" });
    return (
      <>
        <Cap data-testid="global-stop-since">{[stop, since, mark.data.reason].filter(Boolean).join(" · ")}</Cap>
        <Button size="sm" loading={change.isPending} data-testid="global-stop" onClick={() => change.mutate("resume")}>
          {t({ ko: "전체 재개", en: "Resume everything", ja: "すべて再開", zh: "全部恢复" })}
        </Button>
      </>
    );
  }
  return (
    <AlertDialog
      danger
      trigger={<Button size="sm" variant="destructive" loading={change.isPending} data-testid="global-stop">{stop}</Button>}
      title={t({ ko: "모든 작업을 멈출까요?", en: "Stop everything?", ja: "すべての作業を停止しますか？", zh: "要停止所有工作吗？" })}
      description={t({
        ko: "하고 있는 응답을 모두 중단하고, 중단한 응답은 다시 하지 않아요. 기다리는 메시지, 루틴, 감시, 프로젝트는 재개할 때까지 시작하지 않아요. 답하는 중인 Claude·Codex 세션과 그 안에서 도는 명령은 끝나고, 재개하면 대화가 이어져요.",
        en: "Running turns are interrupted and not run again. Waiting inputs, routines, watches and projects start again only after you resume. Busy Claude and Codex sessions and commands running in them end; the conversation can continue after resuming.",
        ja: "実行中のターンは中断され、再実行されません。待機中の入力、ルーチン、監視、プロジェクトは再開するまで始まりません。応答中のClaude・Codexセッションと実行中のコマンドは終了し、再開後に会話を続けられます。",
        zh: "正在运行的回合会被中断且不会重新运行。等待中的输入、例程、监视和项目在恢复之前不会开始。正在回复的 Claude 和 Codex 会话及其运行中的命令将结束，恢复后可继续对话。",
      })}
      confirmLabel={stop}
      cancelLabel={t({ ko: "취소", en: "Cancel", ja: "キャンセル", zh: "取消" })}
      onConfirm={() => change.mutate("stop")}
    />
  );
}
