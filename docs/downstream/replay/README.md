# 가격 알림 회귀 입력

이 폴더에는 공개 시세 또는 합성 시세만 있다. 포크의 `--replay-alert-ticks`는 각 파일을 독립된 작업공간에서 재생한다. `verify.py`는 실행 파일의 출력과 해당 SQLite 이력을 함께 검사한다. Python 3.10 이상과 이 브랜치에서 빌드한 Opentern으로 저장소 루트에서 실행한다.

```powershell
cargo build --locked --release -p opentern --bin opentern
python -B docs/downstream/replay/verify.py ./target/release/opentern.exe
```

`public-reordered-daily`와 `public-reordered-trade`는 오래된 공개 일봉 메시지와 순서가 뒤집힌 체결을 각각 검사한다. `incident-*` 입력은 지연 시각과 정상 돌파를 분리한 대조군이다. 예상값은 [expected.json](./expected.json)에 있다. 종전 공식 버전의 잘못된 동작을 재현하려면 [별도 테스트 키트](../binance-stale-quote-repro.zip)를 사용한다.
