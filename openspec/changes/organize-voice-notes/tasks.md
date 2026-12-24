# Tasks

按本变更三份规格中场景的先后编号，C1–C9 对应[录音成篇](specs/voice-note-continuity/spec.md)，S1–S13 对应[文字整理](specs/grounded-note-synthesis/spec.md)，R1–R11 对应[分层阅读](specs/voice-note-reading/spec.md)。第 1 组是原库上的短记基线（`e927791d`），第 2–4 组覆盖长录和三端阅读。

勾选表示已完成该项代码及可自动执行的回归。签名真机、真实模型和盲评单列，不随代码一起勾选。

三端路径与行为测试（1.6–1.7、4.2–4.3 共用）

- Apple 共享源码从 `platforms/apple-shared/Sources/` 起，Mac 测 `platforms/apple-shared/Tests/KoeMacUITests/{KoeMacUITests,RecordDetailHighlightJumpTests}.swift`。
- iOS 源码从 `platforms/ios/App/Sources/` 起，测 `platforms/ios/Tests/KoeiOSTests/KoeiOSHostTests.swift`。
- Android 从 `platforms/android/gradle-app/app/src/{main,test}/java/com/semanticcraft/koe/` 起，测 `core/RustSnapshotContractTest.kt` 和 `ui/RecordsWindowAndSearchUiTest.kt`。

## 1. 首批 · 随手录一句，隔天找得到，点开有原话（D1）

- [x] 1.1 为比较同一输入下的变化，在新增的 `crates/koe-runtime/src/tests/voice_notes.rs` 固定九组脱敏用例，接入 `crates/koe-runtime/src/tests/mod.rs`。四条短想法、两条阅读、一条讲解、长独白和长对话各标必留内容与禁止推断，先跑现版记录差距。私人原文、截图和音频不入库。（C4、S1、S2、S4、S5、S7、S8、R1）
- [x] 1.2 在 `crates/koe-runtime/src/processing/mod.rs` 沿用快录和录音豆的授权处理流程，保证先保存、有效转写到达后才自动整理。用十八秒录音断网重开，查时间、时长和本地素材。模拟无模型、静音、失败、只读历史、返回和换设备，断言不强制命名或选模板，不补造内容，不额外采集、上传或重试。（C1、C2、S3、R2、R11）
- [x] 1.3 在 `crates/koe-engine/src/minutes/prompt.rs` 沿用 `MeetingMinutes`，保留对象、困惑、理由、改口和未决问题。用两本书择一、讲解转应用和改读前两章核对主题标题、短概览、正文与出处，撤回项不再当作当前计划。在 `voice_notes.rs` 断言短记取得有效转写后正常成功只请求一次 `MeetingMinutes`，ASR 单独计数。（S1、S2、S5、S6、S8、S9）
- [x] 1.4 在 `crates/koe-engine/src/minutes/grounding.rs` 核对判断、引语和行动的原句与提出者，区分原话和事后归纳。测助手解释、匿名发言、个人建议、可能推迟和插件设想，证据不足时保留不确定性或标待核实。十八秒录音样本「先整理表格，再发给同事」应有两个有序、可查原话的 `SourcedItem` 候选，确认前不生效，不补日期、责任人或执行外发。（S7–S12）
- [x] 1.5 在 `crates/koe-runtime/src/projection/{mod,records,mode_workspaces}.rs` 统一普通和闪记列表。原库无标题归属，始终优先显示可编辑的记录名，不按前缀猜测。不同的生成主题放入短预览，与记录名、有效概览去重。无有效摘要时标明原话摘录或处理状态。在 `crates/koe-runtime/src/tests/projection_contract_tests.rs` 测同书早晚焦点、生成前后改名各自重启、旧名似系统默认值及修订后迟到回包，名称不丢、旧结论不显示。（C8、C9、S1、S13、R1、R2）
- [x] 1.6 接通 Apple `KoeAppleCore/{ModeWorkspacesSnapshot,ReadingOutline}.swift` 和 Android `core/ModeWorkspaceModels.kt`。核对快录与普通列表，Mac `KoeMacUI/{QuickNoteWorkspaceView,RecordListComponents}.swift`、iOS `{IOSQuickNoteWorkspaceView,IOSRecordsView,IOSRecordSearchComponents}.swift`、Android `ui/screens/{QuickNoteWorkspaceScreen,RecordListItems}.kt`。同一快照跑三端测试并对照截图，三端均显示记录名、时间、可用时长和短预览，iOS 也补时长与原话标识。空白或失效时能区分摘录、处理中和失败。（C2、R1、R2）
- [x] 1.7 在 `crates/koe-runtime/src/projection/mod.rs` 复用详情和来源入口。快录与普通详情分别检查 Mac `KoeMacUI/{QuickNoteWorkspaceColumns,RecordDetailView,TranscriptDetailView}.swift`、iOS `{IOSQuickNoteWorkspaceView,IOSRecordDetailView}.swift`、Android `ui/screens/{QuickNoteWorkspaceScreen,RecordDetailScreen}.kt`。跑三端测试，实点单句和两步交代，均无空分析卡、重复概览、单项目录或空栏，每步可静音查原话并返回。缺音频仍可读，缺时间不编秒数。原库重开复测后即可交付。（C1、C2、S7、R3、R7、R10、R11）

首批验收范围　九组虚构材料用于逐句核对原文、出处和顺序。十八秒样本另通过本地语音回调和测试服务验证一次纪要请求、两个候选及隔天只读。三端使用合成材料看图，iOS 模拟器另用真实宿主和测试库点引用、返回。签名真机和原音回听跟踪 [#966](https://github.com/semantic-craft/koe/issues/966)，同源盲评和真实模型质量仍待验证。

## 2. 一次长录保留一个入口（D2、D3）

- [x] 2.1 在 `crates/koe-client-services/src/product_store/{migrate,sqlite}.rs` 处理升级。工作区锁内，完成态 v1 在拒绝旧版前同事务建表并升 v2，保持完成标志。仅有旧 JSON 时沿用原导入，已有完整库时遗留 JSON 不得触发删库重迁。`voice_notes` 每篇一行，`note_id TEXT PRIMARY KEY NOT NULL`、`input_version INTEGER NOT NULL`、`members_json TEXT NOT NULL`，人工资料、成文、长录进度各存可空 `TEXT`，JSON 带格式版本，`NULL` 表示尚无该项。用 `crates/koe-client-services/tests/product_store.rs` 测新库、v1 带遗留 JSON、纯 JSON、中断重开、旧版拒写与兼容回退，核对原记录、片段和人工资料。（C8、C9、R11）
- [x] 2.2 在 `crates/koe-runtime/src/capture/flow.rs` 和 `crates/koe-runtime/src/device/custody/mod.rs` 于切片前辨认采集、导入或传输，防止跨日拆篇和重复取回。测尾部静音不同的 179、180、181 秒独白，末问、原话和重点均可查。另测跨午夜、补传与同文件再次主动导入。各次独立采集各一篇，重传只补缺，字节数或摘要冲突待核实，删设备文件仍须有效 `CustodyReceipt`。（C3–C5、C8）
- [x] 2.3 在 `crates/koe-client-services/src/product_store/mod.rs` 保存有序归属、原始区间、文件偏移、空档与逐次标记，避免重切后错位。重开验证普通片段只属一篇，首个入口稳定，旧记录归属不清时保持原样，同日无关录音、全天听记暂停前后和会议不串用。仅开录成功后可标记，切点归后段，终点和缺口处仍可找回。（C3–C9、R8）
- [x] 2.4 在 `crates/koe-runtime/src/workspace/transcript_edit.rs` 保留校订前后原话、身份依据和旧引用映射，避免错结论回流。改否定词、数字、身份、重点或归属及补段后，验证同事务推进版本、撤旧文、索引和候选，迟到或发布失败均不复活。人工决定保留并提示依据变化，单改标题不重算。（C7、C8、S13）
- [x] 2.5 在 `crates/koe-runtime/src/workspace/trash.rs` 联动回收与恢复，防止正文或来源残留。测回收中返回结果无效，检索、候选和回顾撤下，恢复复核版本，单删来源留缺口。按原授权永久删除后查正文、校订、缓存与引文已清，其他篇共用资产和选择保留的事项仍在。（C7–C9、S13、R10）

## 3. 跨段读懂改口与未决问题（D4）

- [x] 3.1 在 `crates/koe-engine/src/minutes/note_blocks.rs` 按有效录音每十分钟分块并收尾，带相邻前情与重点，避免漏掉跨界句。换切点测暂停不计、原时刻不移、按句首归属、超长细分后无重漏，缺段不补因果。无时间旧文只按明确请求依原序处理。（C2、C4、C6、C7、R8、R11）
- [x] 3.2 在 `crates/koe-runtime/src/processing/{mod,voice_queue,voice_note}.rs` 按篇记录长录请求范围、授权、尝试及已完块。在同目录 `tests.rs` 注入失败、取消与重启，已知失败限次重试，结果不明须等用户明确重试，单次授权不追加。沿用 `RequestKey`，回包复核成员版本、本次尝试及存活状态。变更前情、原话、身份、重点、范围、模型或提示版本后不得误用缓存，成篇后清理暂存。（C2、C7、C8、S13）
- [x] 3.3 在 `crates/koe-engine/src/minutes/assembly.rs` 和 `product/record/voice_note.rs` 按原句组装并校验标题、概览、正文和候选，跨片出处持久化为 `SourceRef(record_id, segment_id)` 加原文版本与句内范围。`ProductStore` 在 2.1 同目录 `mod.rs` 与 `sqlite_fts.rs` 同事务写成文、出处、候选和索引，运行时 `processing/mod.rs` 提交成功才经 `projection/mod.rs` 发布新 `generation`。`product_store.rs` 测事务失败或结果不明后重开核对落盘，不能半更新或重复写。`crates/koe-runtime/src/processing/tests/hour.rs` 换切点复测一小时三主题、三问及第 5、26、50 分钟的改口，逐处可查，仅提当前行动，按篇、原话范围和动作防重，保留确认与驳回，匹配不清提示核实。容量不足先在块内压缩同源引文，仍超限则保留原序、提示缺口，不增设服务或追加请求。漏排按序可读，漏掉后续提议时暂缓采纳早先计划。（C4、C7、C8、S4–S13）

## 4. 从主题找到原话，再回原处（D5）

- [x] 4.1 在 `crates/koe-client-services/src/product_store/sqlite_fts.rs` 与 `crates/koe-runtime/src/projection/records.rs` 排序分页前归篇，让次要话题也能找到。跨页搜标题、正文和原话，命中直达篇内，底层片段不重复出现。对照列表、回顾、Markdown、CLI、MCP 仅取当前内容与各自出处，旧链接和大小限制仍有效。（C4、C5、C9、S13、R1、R4、R11）
- [x] 4.2 按发言顺序、话题连续性和暂停独立划原文章节，在 `crates/koe-runtime/src/projection/chapter_tests.rs` 验证。沿用 `HostIntent`、`host/selection.rs` 和带 `generation` 的快照。Rust 保持稳定入口、校验版本和定位来源，三端视图保留滚动和展开状态。沿 1.6 解码和列表、1.7 详情接入两份目录，Apple 用 `KoeAppleCore/{HostCommand,ReadingOutline}.swift`，Android 用 `core/HostCommandModels.kt` 和 `ui/screens/StructuredOutline.kt`。在 `crates/koe-runtime/src/tests/navigation_tests.rs` 和三端测三主题五章、两主题一章，按原句连续覆盖不重叠，无可靠章界保留有序原文。从列表直达末段质疑，展开查两处原话，返回恢复原处，重排按来源找回或提示刷新。（C4、R4–R7、R11）
- [x] 4.3 在 `crates/koe-runtime/src/capture/playback.rs` 及 4.2 意图、选择和两份目录中，以篇内复合来源、原文版本和范围定位，查看文字保持静音，明确回听才核对本地资产和偏移。在 `navigation_tests.rs` 与三端测同句 01:47、01:49 两处人工重点均可从相关主题进入、分别返回，与自动提炼可辨。第二片重号引用只定位该片文字、说话者和音频，缺资产或时间如实提示。（C3、C8、R8–R10）

## 长录验收范围

- **一次录音一篇（D2、D3）**　`crates/koe-client-services/tests/product_store_voice_*.rs` 覆盖归属、校订、删除和原子发布。旧版建库后另放入遗留 JSON，升级到 v2，再用旧版打开会拒写。兼容构建重开保留人工资料。回退须使用兼容 v2 的构建。同一秒主动导入同一 WAV 两次，重开仍各有音频。录音豆用模拟传输覆盖 179、180、181 秒、重传和冲突，在 `processing/tests.rs` 核对分片齐备后按篇派发。
- **改口与出处（D4）**　`processing/tests/hour.rs` 把六句虚构转写放在一小时时间线上，分别在第 9、27 分钟和第 29、46 分钟切片。两组预设回包都经过六次提取、一次统稿，次日重开无请求。最初想法、反对理由和最后改口均可查，保留三个未决问题，只提议先读前两章。另用 `minutes/assembly_tests.rs` 核对容量不足及漏掉后续提议时的降级。
- **检索与阅读（D5）**　CLI、MCP 按篇列出，原片链接仍可读。一次选中三片只导出一份 Markdown，保留逐句出处。改动末句后旧计划和待审建议撤下。Rust 回归核对三主题五章、同句两次标记和第二片重号。Apple 见 `VoiceSourceTests.swift`、`QuickNoteReadingTests.swift`、`IOSDetailWorkflowTests.swift`、`IOSQuickNoteTests.swift`，Android 见 `VoiceSourceTest.kt`、`ModeWorkspaceUiTest.kt`。
- **界面实测**　Mac 用离屏渲染，Android 用 Robolectric。iOS 模拟器运行应用和 Rust 宿主，使用测试库从快录及普通详情跨片查看 `[S6]`、`[S3]`，分别定位 50:01 与 50:03 两次标记，查看及返回均保持暂停。缺音频时仍能读原话。

## 单列验收

签名安装、真机录制与实际回听见[短记 #966](https://github.com/semantic-craft/koe/issues/966)和[长录 #968](https://github.com/semantic-craft/koe/issues/968)，实体录音豆见 [#915](https://github.com/semantic-craft/koe/issues/915)。真实模型与同源盲评仍待验证，预设回包只能核对整理流程和出处。

每批按[设计逐项验收](design.md#逐项验收)核对 P1–P6，无影响项写明理由。各项跑对应测试，集成后串行跑 `./scripts/check`，查看三端界面截图。对同源输入随机盲评现版与新版，另用留出材料复验找主旨、转折、未决问题与原话的成功率和耗时，记录请求次数，不记录私密内容。缺同源音频不宣称质量相当。
