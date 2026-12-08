# OpenTern 포크 변경 기록

이 포크의 기준은 [공식 v0.3.18](https://github.com/ahaan-shah/opentern/releases/tag/v0.3.18)이다. 릴리스 태그의 커밋은 `e549ae5`이며 태그 이후의 공식 개발 커밋은 포함하지 않았다.

이번 병합에는 이전 포크 `main` 이후의 [Yahoo 확장장 알림 시세](https://github.com/mayakori/opentern/commit/1a10e25), [발동선 호버 해제](https://github.com/mayakori/opentern/commit/9696957), [직전 마감봉의 돌파 확인](https://github.com/mayakori/opentern/commit/1a2528d)이 모두 포함된다. 공식 #46의 차트 시세 보호와 포크의 시각·순서 검사는 함께 적용한다. 새 알림음 설정과 Windows 로컬 음원은 하나의 재생 경로를 사용한다.

- [기능별 변경과 다음 버전 이식 절차](docs/downstream/README.ko.md)
- [발동선·가격표의 호버 해제](docs/downstream/README.ko.md#발동선-호버-해제)
- [Yahoo 프리·애프터장 현재가로 가격 알림 판정](docs/downstream/README.ko.md#yahoo-확장장-가격-알림)
- [Yahoo 직전 마감봉으로 놓친 돌파 확인](docs/downstream/README.ko.md#조회-사이에-놓친-yahoo-가격-돌파)
- [가격 알림 회귀 검사와 공개 입력](docs/downstream/replay/README.md)
- [공식 버전에서의 지연 시세 재현 자료](docs/downstream/binance-stale-quote-repro.zip)

이 소스를 설치하려면 포크에서 빌드한 실행 파일을 사용한다. 소스 병합은 설치 프로그램이나 GitHub Release를 발행하지 않는다. 앱의 기본 업데이트 확인은 원본 저장소를 조회하므로 공식 업데이트를 설치하면 포크 실행 파일이 교체된다.
