# OpenTern 포크 변경 기록

이 포크의 `main`은 [공식 v0.3.17](https://github.com/ahaan-shah/opentern/releases/tag/v0.3.17)을 기준으로 한다. [기존 로컬 수정 14개의 통합](https://github.com/mayakori/opentern/commit/4c4400b)과 [그리기 우클릭 취소](https://github.com/mayakori/opentern/commit/de667f4)를 포함한다. 이후 Windows 알림의 발동 종목 전환, 시간봉 Space 확정, 새 탭 기본 지표 템플릿과 발동선 Breathing을 추가했다. 현재 Windows 설치본의 소스 기준은 `6eb6ea2`다.

- [기능별 변경과 다음 버전 이식 절차](docs/downstream/README.ko.md)
- [가격 알림 회귀 검사와 공개 입력](docs/downstream/replay/README.md)
- [공식 버전에서의 지연 시세 재현 자료](docs/downstream/binance-stale-quote-repro.zip)

이 소스를 설치하려면 포크에서 빌드한 실행 파일을 사용한다. 소스 병합은 설치 프로그램이나 GitHub Release를 발행하지 않는다. 앱의 기본 업데이트 확인은 원본 저장소를 조회하므로 공식 업데이트를 설치하면 포크 실행 파일이 교체된다.
