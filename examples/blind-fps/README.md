# Blind FPS

Futty 엔진으로 만든 3D 점령 FPS입니다. **1대1**과 **2대2**에서 각각 **지하역 대합실**과 **정전된 물류창고**를 선택할 수 있습니다. 1대1은 시작 지점을 중앙에 더 가깝게 배치했습니다.

## Windows에서 참가

클라이언트 압축을 풀고 **Game.exe**를 열면 시작 메뉴가 나옵니다. **1v1** 또는 **2v2**와 맵을 고른 뒤 **Find match**를 누르면 방 코드 입력 없이 공개 대기열로 들어갑니다. 같은 모드와 맵을 고른 두 명 또는 네 명이 모이면 시작됩니다. **Esc**로 취소하고 **F6**으로 메뉴에 돌아갑니다.

```powershell
.\Play.cmd -Server 49.50.143.148
```

메뉴에서 1은 지하역, 2는 물류창고, Enter는 매칭 시작입니다. 비공개 서버에 참가할 때는 **Server settings**에서 호스트 주소와 방 코드를 입력합니다. F1은 조작표를 열고 닫습니다. `-Map station` 또는 `-Map warehouse`를 지정하면 해당 맵에 바로 접속합니다.

## 게임 설정과 훈련장

**Settings**에서 이동·사격·재장전·지팡이·점령 신호 키, 마우스 감도, 전체·게임·메뉴 볼륨을 조절합니다. 변경한 값은 다음 실행에도 적용됩니다. **F10**을 누르면 메뉴와 경기 중에 설정을 열 수 있습니다. 기본값으로 돌아가려면 **Restore defaults**를 누릅니다.

**Training**은 인터넷 연결 없이 혼자 이용할 수 있습니다. 지팡이로 가까운 표적을 드러내고 명중시킨 뒤 점령 구역 안에 8초간 머무세요. 연습 표적은 쓰러져도 2초 후 돌아옵니다. **F6**으로 메뉴에 복귀합니다.

같은 PC에서 먼저 시험하려면 압축을 푼 위치에서 서버와 클라이언트를 실행하세요. 한 PC에서 로컬 테스트 창 네 개를 열 수 있습니다.

```powershell
.\Server.exe --serve-local .\station.futty.scene.ron 37930
```

서버를 켜 둔 채 새 터미널에서 `.\Play.cmd -Map station`을 실행합니다. 물류창고는 파일명을 `warehouse.futty.scene.ron`, 포트를 `37931`, `-Map` 값을 `warehouse`로 바꿉니다.

| 조작 | 키 |
| --- | --- |
| 이동 | WASD |
| 조준 | 방향키 또는 화면을 클릭한 뒤 마우스 |
| 지팡이 | Q |
| 사격과 재장전 | Space 또는 클릭, R |
| 수평 조준 | C |
| 점령 구역 신호음, 마지막 반향 다시 듣기 | G, H |
| 조작표와 설정 | F1, F10 |
| 희미한 지형 윤곽 켜기, 파문 표시 전환 | F3, F5 |
| 마우스 포착 해제와 종료 | Esc, Alt+F4 |

지팡이를 치면 발 앞 지면에서 반경 8.5m까지 파문이 퍼집니다. 벽 반향과 가까운 플레이어의 위치가 방향성 있는 효과음으로 전달됩니다. 적과 아군의 접촉음은 다릅니다. 상대도 가까이 있으면 지팡이 소리를 듣습니다. 발소리는 바닥 재질에 따라 달라집니다.

스테레오 헤드폰을 쓰면 주변 소리의 좌우 위치를 구분하기 쉽습니다. 타일은 짧게 울리고, 고무는 낮고 둔하게 들리며, 금속 발판에는 잔향이 남습니다. 지하역 총성은 짧게 반사되고 물류창고 총성은 더 길게 울립니다. 점령 구역의 신호는 점령 게이지가 찰수록 빨라지며, 경합과 점령 성공에도 각각 별도의 효과음이 납니다.

한 팀만 구역에 머무르면 8초 후 점령합니다. 양 팀이 들어오면 점령과 점수 모두 멈춥니다. 상대의 탈환 중에도 보유팀 점수는 멈춥니다. 보유 중 초당 1점, 60점 선승이며 부활은 5초입니다. 승패를 알린 뒤 12초 후 같은 방에서 새 경기를 시작합니다.

## 소스에서 실행

저장소 루트에서 Futty의 Rust 버전으로 빌드합니다.

```powershell
cargo build --locked -p futty-editor -p futty-mcp
.\target\debug\futty-mcp.exe --serve-local examples/blind-fps/station.futty.scene.ron 37930
```

다른 터미널에서 `examples\blind-fps\Play.cmd -Map station`을 실행합니다. 1대1 지하역을 바로 열려면 서버에서 `station-1v1.futty.scene.ron`과 UDP 37932를 사용하고, 클라이언트에서는 `-Map station-1v1`을 지정합니다. `build_maps.py`로 네 RON 씬을 다시 생성할 수 있습니다. 게임 로직은 `crates/futty-mcp/src/blind_fps.rs`, 화면·음향은 `crates/futty-editor/src/blind_fps.rs`에 있습니다.

## Linux x86-64에 직접 올리기

빌드 머신에 Rust 1.99와 `pkg-config`, ALSA 개발 패키지를 준비합니다. Rocky Linux에서는 `alsa-lib-devel`, Debian·Ubuntu에서는 `libasound2-dev`를 사용합니다. 서버 바이너리는 배포 대상과 호환되는 Linux에서 빌드하세요.

Linux 서버 패키지에는 Rocky Linux 8에서 빌드한 `Server`가 들어 있습니다. 그 패키지를 사용할 때는 설치 명령의 `target/debug/futty-mcp`를 `./Server`로, `examples/blind-fps/`를 압축을 푼 경로로 바꿉니다. 런타임에는 ALSA 공유 라이브러리(`libasound.so.2`)가 필요합니다.

```bash
cargo build --locked -p futty-mcp
sudo install -d /opt/blind-fps /etc/blind-fps
sudo install -m 0755 target/debug/futty-mcp /opt/blind-fps/Server
sudo install -m 0644 examples/blind-fps/*.futty.scene.ron /opt/blind-fps/
sudo install -m 0644 examples/blind-fps/deploy/blind-fps@.service /etc/systemd/system/
```

`/etc/blind-fps/<이름>.conf`에 각 방의 `FUTTY_BIND=사설IPv4:포트`를 설정합니다.

| 이름 | 모드 | UDP 포트 |
| --- | --- | ---: |
| `station` | 지하역 2대2 | 37930 |
| `warehouse` | 물류창고 2대2 | 37931 |
| `station-1v1` | 지하역 1대1 | 37932 |
| `warehouse-1v1` | 물류창고 1대1 | 37933 |

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now blind-fps@station blind-fps@warehouse
sudo systemctl enable --now blind-fps@station-1v1 blind-fps@warehouse-1v1
sudo journalctl -u 'blind-fps@*' -n 20
```

공개 대기열을 열려면 해당 방의 `.conf`에 `FUTTY_PUBLIC_MATCHMAKING=1`을 추가하고 그 서비스를 재시작하세요. 이 설정의 기본값은 비공개입니다. 비공개 방은 시작 로그에 참가 코드를 출력하며, 서버 재시작 시 새 코드가 발급됩니다.

Windows 클라이언트는 공인 IPv4에서 모든 방에 **TCP 3000** 중계기로 접속합니다. 중계기는 선택한 모드와 맵의 UDP 방으로 전달합니다. 공인 방화벽에서는 **TCP 3000**을 허용하세요. 사설 IPv4와 로컬 호스트에서는 클라이언트가 UDP에 직접 접속합니다.

```bash
sudo install -m 0644 examples/blind-fps/deploy/relay.py /opt/blind-fps/
sudo install -m 0644 examples/blind-fps/deploy/blind-fps-relay.service /etc/systemd/system/
echo FUTTY_UPSTREAM=192.168.0.61 | sudo tee /etc/blind-fps/relay.conf
sudo systemctl daemon-reload
sudo systemctl enable --now blind-fps-relay
```

`FUTTY_UPSTREAM`을 Futty 서버가 대기 중인 사설 IPv4로 설정하세요. 비공개 테스트는 모드와 맵에 맞는 방 코드를 참가자에게 전달하세요.
