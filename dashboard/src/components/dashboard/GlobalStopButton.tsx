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
        ko: "하던 응답은 모두 중단되고 다시 하지 않아요. 답하던 Claude·Codex 세션과 그 안에서 도는 명령도 끝나요.\n메시지, 루틴, 감시, 프로젝트는 재개할 때까지 기다려요. 대화는 재개한 뒤 이어져요.",
        en: "Running turns stop and are not run again. Busy Claude and Codex sessions end, along with the commands in them.\nMessages, routines, watches and projects wait until you resume. Conversations can continue after that.",
        ja: "実行中のターンは中断され、再実行されません。応答中のClaude・Codexセッションと実行中のコマンドも終了します。\nメッセージ、ルーチン、監視、プロジェクトは再開するまで待機します。会話は再開後に続けられます。",
        zh: "正在运行的回合会中断且不会重新运行。正在回复的 Claude 和 Codex 会话及其运行中的命令也会结束。\n消息、例程、监视和项目会等到恢复后再开始。恢复后可继续对话。",
      }).split("\n").map((line) => <span key={line} className="block not-first:mt-2">{line}</span>)}
      confirmLabel={stop}
      cancelLabel={t({ ko: "취소", en: "Cancel", ja: "キャンセル", zh: "取消" })}
      onConfirm={() => change.mutate("stop")}
    />
  );
}
