# OpenTern 개인 포크 변경 기록

다음 업스트림 `main` 업데이트 때는 [기능별 변경 이력과 이식 절차](https://github.com/mayakori/opentern/blob/codex/downstream-changes/docs/downstream/README.ko.md)부터 확인한다.

| 무엇이 필요한가 | 자료 |
|---|---|
| 설치본에 반영한 코드와 기능별 커밋 | [codex/downstream-changes 브랜치](https://github.com/mayakori/opentern/tree/codex/downstream-changes) · [공식 v0.3.16 이후 앱 변경 13개](https://github.com/mayakori/opentern/compare/01a68631d248a768bc84ca56edb9f59fbb6fedf3...1e44a8e4c935a5857c583ac1f721f90668f3b30d) |
| 다음 버전에서 확인할 동작 | [알림·Windows·관심목록·미국 2년물·개인 지표·차트 설정](https://github.com/mayakori/opentern/blob/codex/downstream-changes/docs/downstream/README.ko.md) |
| 가격 알림 수정 검증 | [공개 테스트 입력과 실행 방법](https://github.com/mayakori/opentern/tree/codex/downstream-changes/docs/downstream/replay) |
| 공식 버전에서 같은 문제 재현 | [소스와 캡처를 포함한 ZIP](https://github.com/mayakori/opentern/blob/codex/downstream-changes/docs/downstream/binance-stale-quote-repro.zip) |

2026-12-07 보존 기준은 공식 v0.3.16 위의 `1e44a8e`다. 공식 v0.3.16과 v0.3.17에서 가격 알림 버그를 재현했고, 수정 효과는 v0.3.16 기반 설치본에서 확인했다. 이 문서를 포크 기본 브랜치에 추가한 작업은 앱 코드의 업스트림 병합이나 버전 변경을 포함하지 않는다.
