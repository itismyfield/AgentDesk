# #10203 agy 보관과 복귀

모델 커밋 626516bad2에서 직전 커밋과의 차이만 선택했다.
`python3 scripts/ci/statecharts_tlc.py --jar ~/.cache/tla2tools/tla2tools.jar --base HEAD^ --head HEAD --jobs 3`

| 설정 | TLC 결과 |
|---|---|
| HoldBefore | NoStandbyRun 위반 |
| ExpiryBefore | NoSilentDrop 위반 |
| Hold | NoStandbyRun, NoSilentDrop, NoCrossNodeRedelivery, HeldEventuallySettled 통과 |
| Before, BeforeReverse | NoCrossNodeRedelivery 위반 |
| 기본, Incident | 위반 없음 |

7/7 기대 일치, 10.2초, STEP_RC=0. AgeLimit은 경계 전후를 나타내는 추상 시간 2단위다.
선호 노드가 결국 lease를 유지하고 CatchUp과 Deliver에 약한 공정성이 성립한다고 가정한다.
만료 안내는 CatchUp의 한 전이로 모델링하므로 Discord 전송 실패는 다루지 않는다.
