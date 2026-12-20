# SoundBridge

让手机的蓝牙音频从 Windows 11 电脑播放（蓝牙 A2DP 接收）。
SoundBridge 用 Rust 实现，通过 Windows 的 `AudioPlaybackConnection` 接收音频，界面使用 `windows-reactor` 和原生 WinUI 3，音量由 Core Audio 控制。项目灵感来自 [AudioPlaybackConnector](https://github.com/ysc3839/AudioPlaybackConnector)。

## 功能

- **托盘图标**：跟随系统深浅色，连接时图标点亮；右键菜单使用原生 Win11 菜单（支持深色模式）
- **托盘弹出面板**按需显示已配对的设备，使用 WinUI 3 控件，失焦时收起
- **自动连接**：在设备旁勾选「自动连接」，设备进入范围后自动连接，失败时逐步延长重试间隔
- **恢复上次连接**：启动时重连上次退出时已连接的设备
- **蓝牙关闭提示**：面板内一键打开蓝牙
- **系统通知**：连接或断开时弹出 Toast，可在通知里直接断开
- **设置窗口**按类别显示设置，使用 Fluent 开关和选择器，支持系统 Mica 窗框
- **中英文界面**：跟随系统语言

### 来自原项目 PR 与 issue 的改进

| 来源 | 功能 |
|---|---|
| PR #54，issue #14 #49 #50 | **手机音频独立音量**：面板中的滑块只调节手机传来的声音，不影响电脑主音量；调到 0 时直接静音，避免残留杂音 |
| PR #54 | **锁定手机音量键**：在没有键盘鼠标操作时发生的主音量变化（即来自手机音量键的变化）会被自动还原 |
| PR #54，issue #49 | **禁用蓝牙绝对音量**：一键修改系统注册表（会弹出 UAC，重启后生效），可随时恢复 |
| PR #54 | **使用帮助**：设置中的使用技巧，以及 Windows 自身的限制说明 |
| PR #51，issue #42 | **重连更稳**：同一设备不会叠加两条连接，只清理当前的连接实例，断开后等待约 2 秒再重连 |
| PR #46，issue #17 #37 | **单实例** + **首次运行通知**：告诉用户程序在通知区域运行 |
| PR #16 | 开机自启 |
| issue #6 | 按设备开启自动连接 |
| issue #12 #37 #48 | 多台设备同时连接，各自独立断开 |
| issue #36 #21 | **命令行控制**，见下文 |
| issue #11 | 设备列表实时更新，打开面板时无需重新搜索 |

## 命令行

首次运行时，SoundBridge 会驻留在托盘，点击图标打开面板。命令会转发给已在运行的实例，可用于脚本、快捷方式或任务计划程序。

```text
SoundBridge.exe --open                  显示弹出面板
SoundBridge.exe --connect "vivo X200"   按设备 ID、完整名称或唯一匹配的名称片段连接
SoundBridge.exe --disconnect "vivo"     断开一台设备
SoundBridge.exe --disconnect            断开所有设备
SoundBridge.exe --exit                  断开所有连接并退出
SoundBridge.exe --background            启动时不显示面板
```

## 已知限制

- Windows 的 A2DP 接收只支持 SBC 编码，不支持通话和麦克风。
- 另一台 Windows 电脑无法作为音源出现在列表中。
- 暂不支持指定输出设备（issue #28），这需要未公开的系统接口。
- 暂不支持在电脑上控制手机的播放和暂停（issue #44 #27 #9）。

## 诊断日志

连接、断开、重连冷却和音量控制错误会记录到 `%LOCALAPPDATA%\SoundBridge\soundbridge.log`。每次连接后，SoundBridge 都会查找手机的 A2DP 播放会话，并在约 3 秒后再次检查，以便识别稍晚出现的会话。

若手机已连接却没有声音，Windows 的 A2DP 接收音频流可能没有正常启动。SoundBridge 会在能唯一匹配手机接收端口和活动播放会话时检查起始电平。如果端口显示已连接、会话未静音，且持续约 2 秒没有信号，程序会仅将该手机会话静音约 1 秒再恢复。每次连接最多尝试一次，检测到声音后停止检查。日志中的 `A2DP SNK` 条目记录检查结果。检测只读取电平，不录音。

如果仍然无声，可以让手机持续播放音乐，点击托盘面板里的手机音量图标静音，等约 1 秒后再点一次恢复。部分驱动不提供端口状态或会话电平，此时程序会跳过自动恢复。如果会话不支持 `ISimpleAudioVolume`，音量滑块会改用 `IChannelAudioVolume` 调节各声道。

## 构建

在 Windows 上安装 Rust 1.95 或以上版本的 MSVC 工具链，以及带「使用 C++ 的桌面开发」和 Windows SDK 的 Visual Studio Build Tools。

```powershell
cargo build --locked --release
.\target\release\SoundBridge.exe
```

构建时会下载并部署 Windows App Runtime 2.6.4。分发时请将 `SoundBridge.exe` 与输出目录里的运行时 DLL、资源文件及其目录一起打包。要生成 ARM64 版本，安装 MSVC ARM64 构建工具，运行 `rustup target add aarch64-pc-windows-msvc`，然后在构建命令末尾添加 `--target aarch64-pc-windows-msvc`。

## 从旧版升级

先退出正在运行的旧版，然后从固定位置启动新的 `SoundBridge.exe`。新版直接读取 `%LOCALAPPDATA%\SoundBridge\settings.json`，包括设备的自动连接选择、上次会话、主题和音量。若更改了 EXE 的存放位置，在设置中重新开启「开机自动启动」即可更新登录时使用的路径。

首次从新位置启动时，程序会更新当前用户的开始菜单快捷方式和通知操作处理程序。点击通知可以打开面板，点击已连接设备通知中的「断开」会针对该设备操作。

## 验证

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets
```

在可用的 Windows 桌面上，使用 `cargo test --locked --all-targets -- --include-ignored` 还能检查完整的后台启动、命令转发和退出。该测试使用独立的临时配置目录。

## 目录

| 路径 | 说明 |
|---|---|
| `src/audio.rs`、`src/audio/` | 设备监听、并发连接、重连、蓝牙开关及音量控制 |
| `src/app.rs`、`src/host.rs` | 应用生命周期、单实例和 Windows 消息循环 |
| `src/shell/` | 托盘、通知和开机启动 |
| `src/ui.rs`、`src/ui/` | 弹出面板、设置窗口、控件布局和外观 |
| `Strings/*/Resources.resw` | 中英文文案，Cargo 构建时校验并嵌入应用 |
| `examples/generate-icons.rs` | 运行 `cargo run --example generate-icons` 重新生成图标，可在 `--` 后指定输出目录 |
