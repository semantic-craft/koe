# DJI Mic Mini 2S 的多格式录音导入与设备集成

## 状态与目标

- **状态：** 已采纳；Phase 1 + Phase 2 基础集成（流式 WAV、充电仓卷识别、IF4 Bulk DUML 状态机与实机修正）已于 `#859`、`#864` 合入。产品级 DJI-First 定位、自动音源优先级与四阶段演进路线由 [ADR 0006](0006-dji-first-product-architecture.md) 承接（替代下文「与 D3200 并列」的早期表述）。
- DJI Mic Mini 2S（2 TX + 1 标准 RX + 充电仓）最初按与 D3200 并列的主力采集设备接入，现已由 [ADR 0006](0006-dji-first-product-architecture.md) 升格为唯一一等专属硬件。桌面使用 48 kHz 实时音频，外出使用 TX 14.5 GB 内录存储（24-bit PCM / 32-bit Float），回仓后使用标准充电仓约 34 MB/s 的 USB 导出能力。

## 与 Responsay 的互操作边界

macOS Responsay v1.43.0+ 独占 USB `0x2CA3:0x4015` Interface 0 Consumer HID 的键控联动。Koe 严禁申领、读取或写入 IF0 HID，也不拦截该接口的按键事件。实时音频使用系统原生 USB Audio 输入，设备状态独立通过 Interface 4 AltSetting 1 USB Bulk（IN `0x84`、OUT `0x04`）的 DUML v2 状态流监听 RX/TX 电量、在仓状态及 TX 实体内录键的 `rec` 跳变。离线录音经充电仓 USB Mass Storage 自动增量导入。

## Helios 定版协议证据

以下为 2026-12-04 用户提供的 Helios 实机捕获脱敏向量，设备为 `0x2CA3:0x4015`。

| 接口 | 实机拓扑 |
| --- | --- |
| IF0 | Consumer HID，由 Responsay 独占 |
| IF1 / IF3 | USB Audio，48 kHz / 2ch |
| IF4 | `class=0xff sub=0xf0 proto=0x01`；`SetAlternateInterface(1)` 成功；Bulk IN `0x84`，OUT `0x04` |

DUML v2 帧头 CRC-8 覆盖 `[0..3)`，初始值 `0x77`，反射多项式 `0x8C`。帧尾 CRC-16 覆盖 `[0..plen-2)`，初始值 `0x3692`，反射多项式 `0x8408`。四类实机帧的 CRC-8 与 CRC-16 均校验通过。

| 长度 | 帧类型 | 证据 |
| --- | --- | --- |
| 54 | RX 状态，`set=0x5b, id=0x03, typ=0x03` | 当前 0 颗 TX 连线 |
| 73 | RX 身份，`set=0x5b, id=0x03, typ=0x01` | 固件 `10.00.03.02`（`payload[8]=0x12` 为 `4B 固件 + 14B 序列号` 的 TLV 长度，`payload[9..13]=[02,03,00,0a]` 逆序十进制即 `10.00.03.02`），设备名 `DJI Mic Mini 2S`，序列号及地址后缀已脱敏 |
| 14 | 保活，`set=0x5b, id=0x04` | 短帧 |
| 29 | 周期广播，`set=0x00, id=0x32` | 实测载有明文序列号，完整帧不归档 |

RX 状态帧：

```text
55 36 04 3d 5a 02 b4 ec 00 5b 03 03 26 00 03 00 00 00 00 20 80 31 0c 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 03 00 00 00 00 00 00 00 12 00 00 00 d2 90
```

保活短帧：

```text
55 0e 04 66 5a 02 d0 ec 00 5b 04 0c 39 60
```

`FlightRecorder` 在持久化、诊断导出及回放证据形成前，必须强制脱敏 `set=0x00, id=0x32` 和 `typ=0x01` 中的序列号与地址后缀；身份帧原始载荷不得明文落盘。

## 四层落位与里程碑

| 层级 | 职责 |
| --- | --- |
| Engine | 流式 WAV 格式校验、峰值归一化 PCM16 转码、16 kHz 单声道取样；后续 DUML v2 帧校验与设备状态规则 |
| Client | 单写工作区内源文件 SHA-256 幂等导入、原子音频落盘，将有效托管音频交给后续转写 |
| Runtime & Host API | 复用录音导入、采集状态、设备投影、可用性守门和脱敏诊断 |
| Native Hosts | 系统音频输入、卷挂载事件、USB Bulk 传输适配；状态归 Rust |

1. **Phase 1A（PR 1）**：流式多格式 WAV 引擎和大文件入库（单 WAV 上限 2 GiB，其他文件 256 MiB）。保留 PCM16 源文件字节及已有导入 ID，高位深和扩展格式转为标准 PCM16，Float 超电平先扫描有限峰值再保留相对动态。复用当前导入与转写命令，零新增 C ABI 符号。
2. **Phase 1B**：识别充电仓的挂载卷，自动增量发现 WAV 文件；源文件完整稳定后再入库，拔插中断可按内容身份幂等重试。第一阶段绝不自动删除卡中录音、清空或格式化 TX。
3. **Phase 2A**：接入 IF4 Bulk DUML v2 状态机和脱敏飞行记录，维护 RX/TX 电量、在仓及在线状态。
4. **Phase 2B**：根据 TX 实体内录键 `rec` 真实跳变与可用音频源推进会话；录音准入必须确认 RX 音频输入实际可用、在线 TX 可用及真实音频采集，防止空接收器或断线状态下「录空气」，并在失去可用性时明确投影未录音空档。
5. **Phase 3**：预留 BLE `0xFFF4` 直连 TX 方案，待独立协议和设备验收。
6. **Phase 4**：预留 2TX/4TX `0x4115` 硬件分轨及说话人绑定；按硬件音轨证据建立身份映射。

## 待补真机证据

2026-12-06 在 Helios 实机（`0x2CA3:0x4015` RX + 充电仓双 TX 挂载）已补齐以下脱敏真机证据并回归入库：

- **TX2 在线状态帧（86 B，`set=0x5b, id=0x03, typ=0x03`）**：验证 TX2 槽位（`slot=1`，`block[0]=0x02, block[1]=0x02`）、离仓满电（`battery=1, charging=false`）、剩余录音时长 `29.3 / 29.5h`（`0x0125 / 0x0127`）与 `DjiSession::ingest` 解析完全一致；`DjiUsbBulkBridge` 必须持有 `IOCFPlugInInterface` 直到关闭接口，避免首包 `ReadPipeTO` 触发 `0xe00002cd`（`kIOReturnNotOpen`）秒断。
- **充电仓 USB Mass Storage 双盘实机拓扑**：TX1/TX2 分别挂载为无分区表 FAT32 卷 `/Volumes/NO NAME` 与 `/Volumes/NO NAME 1`（`DADeviceModel: Mic Tx`，均含独立非空 `DAVolumeUUID`），目录及命名格式为 `TX_MIC001_YYYYMMDD_HHMMSS/TX<01..02>_MIC<nnn>_YYYYMMDD_HHMMSS_orig.wav`。
- **24-bit 48 kHz Broadcast WAV 实机头结构**：依次包含 `fmt `（16 B，PCM 24-bit 48 kHz mono）、`bext`（602 B）、`iXML`（998 B）、`cue `（28 B）、`PAD `（31072 B），`data` 块起于 `0x8000`；实测固件在 `RIFF` 与 `data` 长度字段均写入含 8 字节块头的长度（`riff_size == file_len` 且 `data_start + data_len == file_len + 8`，而 `file_len - data_start` 精确对齐 3 字节采样边界）。

仍待后续真机验证项：

- TX 实体内录键 `rec` 实时跳变向量（双 TX 同时在线、在仓及断线组合）与 32-bit Float 内录实机样本。
