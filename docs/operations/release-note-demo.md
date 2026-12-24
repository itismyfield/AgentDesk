# 릴리스 노트의 선택적 시연 영상

해당 호에서 실제로 릴리스된 기능을 보여 줄 수 있을 때만 짧은 영상 하나를 고른다. 시험 계정·채널·화면만 사용하고, 업로드 전 클립 전체와 포스터에 개인 대화·계정·토큰이 없는지 확인한다. 보여 줄 기능이 없으면 영상이나 빈 영상 블록을 만들지 않는다. 검증 캡처는 그대로 유지한다.

## 생성기 연결

운영 생성기와 인덱스는 이 저장소 밖에 있다. 기존 `main-watch/release-notes/generate.py`의 `pick_captures`는 해결된 이슈의 `captures/index.tsv`에서 **이슈 번호, 상대 파일 경로, 한 줄 설명**을 읽고 같은 경로는 마지막 행을 쓴다. `attach_captures`는 그림을 WebP로 줄이고, `asset_request`는 모든 첨부에 `image/webp`를 지정한다. 기존 생성기에 영상 행만 추가하면 공개되지 않는다. 서버·대시보드 배포 후 다음 변경을 생성기에 먼저 적용한다.

1. 그림은 기존 세 열과 기존 변환을 유지한다. 영상 행만 네 번째 열에 **같은 이슈의 그림 행에서 사용할 포스터의 상대 경로**를 둔다. 영상은 그림 축소·자동 캡처 개수에서 제외한다. 선택 기간에 해결된 이슈만 허용하고 절대 경로 및 `..`를 거부한다. 실제 파일을 해석한 뒤에도 캡처 디렉터리 안에 있는지 검사한다.
2. 선택한 영상은 코덱이나 확장자를 바꾸지 않고 `out/<호>/assets/<period_end>-<issue>-demo.mp4` 또는 `.webm`에 둔다. 브라우저 호환성을 위해 H.264 MP4 또는 VP8/VP9 WebM을 권장한다. `posterName`은 같은 호·이슈의 그림 처리에서 **실제로 생성된** 자산 이름을 재사용한다. 포스터가 없거나 검증에 실패한 영상은 노트에 연결하지 않는다.
3. 기존과 같이 자산 PUT 후 노트 PUT 순서를 유지한다. `asset_request`의 고정 MIME을 아래처럼 바꿔 **읽을 때부터** 매체별 상한을 적용한다. 인증 헤더 처리와 신뢰된 API 목적지는 기존 그대로 둔다. 선택한 자산 중 하나라도 2xx가 아니면 노트 PUT을 하지 않는다.

```python
def asset_payload(path):
    mime = {
        ".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg",
        ".webp": "image/webp", ".mp4": "video/mp4", ".webm": "video/webm",
    }[path.suffix.lower()]
    limit = (16 if mime.startswith("video/") else 2) * 1024 * 1024
    with path.open("rb") as stream:
        payload = stream.read(limit + 1)
    if not 0 < len(payload) <= limit:
        raise ValueError("release note asset size outside allowed range")
    return mime, payload
```

`index.tsv` 예시(탭 구분, 가상 이슈·파일):

```text
8679	2026-12-24/8679-preview.png	시연 전 검증 화면
8679	2026-12-24/8679-demo.webm	시험 화면에서 새 기능 사용	2026-12-24/8679-preview.png
```

4. `a2ui.py`의 `data_model`·블록 목록과 생성기 쪽 `renderer/catalog/custom-components.json`에 `DemoVideo` (`video`, `/videos/<순번>`)를 등록한다. 아래는 기존 `captures` 및 `VerificationCapture`를 대체하지 않는 추가분이다. 데이터가 없으면 `videos`와 대응 블록을 모두 생략한다. URL이나 임의 Markdown을 전달하지 않는다.

```json
{"videos":[{"issue":8679,"caption":"시험 화면에서 새 기능 사용","assetName":"2026-12-24-8679-demo.webm","posterName":"2026-12-24-8679-preview.webp"}]}
```

```json
{"id":"demo0","component":"DemoVideo","video":{"@path":"/videos/0"}}
```

## 실제 호 확인

기존 노트 링크 `/calendar?note=<id>`로 해당 호를 390px 뷰포트에서 연다. 검증 그림과 포스터가 보이고 첫 프레임 전 자동 재생이 없어야 한다. 직접 재생을 누르고 중간 위치로 이동해 영상이 이어지는지, 문서의 `scrollWidth`가 뷰포트를 넘지 않는지 확인한다. 자산 GET은 기존 접근 경계를 유지하며, 영상은 단일 바이트 범위 요청 시 206과 `Content-Range`를 반환한다. 유효하지 않은 단일 바이트 범위는 416, 여러 범위·미지원 단위·검증할 수 없는 `If-Range`는 전체 200이다.

실제 배포 SHA, 노트 ID·확인 시각, 업로드한 영상·포스터·검증 그림 ID, 수동 재생 결과와 그림이 보이는 화면을 함께 기록한다. 로컬 샘플·모의 HTTP 응답은 이 증거를 대체하지 않는다.
