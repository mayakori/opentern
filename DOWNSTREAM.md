# OpenTern 포크 변경 기록

이 포크의 `main`은 [공식 v0.3.17](https://github.com/ahaan-shah/opentern/releases/tag/v0.3.17)을 기준으로 한다. [기존 로컬 수정 14개의 통합](https://github.com/mayakori/opentern/commit/4c4400b)과 [그리기 우클릭 취소](https://github.com/mayakori/opentern/commit/de667f4)를 포함한다. 이후 Windows 알림의 발동 종목 전환, 시간봉 Space 확정, 새 탭 기본 지표 템플릿과 발동선 Breathing을 추가했다. 기반 커밋 `d148742`에는 실시간 차트 시세 덮어쓰기 방지, Yahoo 확장장 분봉 복구, 미국 주식·ETF 워치리스트의 전 거래일 종가 기준 등락률 수정이 포함돼 있다.

- [기능별 변경과 다음 버전 이식 절차](docs/downstream/README.ko.md)
- [발동선·가격표의 호버 해제](docs/downstream/README.ko.md#발동선-호버-해제)
- [Yahoo 프리·애프터장 현재가로 가격 알림 판정](docs/downstream/README.ko.md#yahoo-확장장-가격-알림)
- [Yahoo 직전 마감봉으로 놓친 돌파 확인](docs/downstream/README.ko.md#조회-사이에-놓친-yahoo-가격-돌파)
- [가격 알림 회귀 검사와 공개 입력](docs/downstream/replay/README.md)
- [공식 버전에서의 지연 시세 재현 자료](docs/downstream/binance-stale-quote-repro.zip)

이 소스를 설치하려면 포크에서 빌드한 실행 파일을 사용한다. 소스 병합은 설치 프로그램이나 GitHub Release를 발행하지 않는다. 앱의 기본 업데이트 확인은 원본 저장소를 조회하므로 공식 업데이트를 설치하면 포크 실행 파일이 교체된다.
