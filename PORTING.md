# SoundBridge Rust 迁移说明

## 入口与模块

| 旧版入口或类型 | Rust 实现 | 保留的行为 |
|---|---|---|
| `Program.Main`、`App.OnLaunched`、`App.Execute`、`Quit` | `src/main.rs`、`app::App`、`host::Host` | 首次启动、后台模式、转发参数、保存最后会话并释放连接 |
| `CommandLine.Parse` | `command_line::CommandLine::parse` | 忽略未知开关、可选断开目标、支持重复开关，先执行断开再执行连接 |
| `ConnectionManager`、`DeviceViewModel`、`RadioService` | `audio::Backend`、`audio::Device` | WinRT 设备监听、按名称或 ID 查找、多设备连接、取消、恢复及蓝牙开关 |
| `AudioVolumeService`、`Interop.CoreAudio` | `src/audio/volume.rs` | 独立调节手机会话音量、零音量静音、声道接口回退、默认设备变更和主音量回滚 |
| `AbsoluteVolumeService` | `src/audio/absolute.rs` | 从设置启动 UAC 帮助进程，更改同一 AVRCP 注册表值，用户取消时保留原设置 |
| `TrayIcon`、`NotificationService`、`StartupService` | `src/shell/` | 托盘菜单、主题变化、通知打开和断开、用户登录项及旧名称迁移 |
| `FlyoutWindow`、`SettingsWindow` 及其 ViewModel、`Helpers.Ui` | `src/ui/`、`app::App`、`windows-reactor` | 托盘附近打开面板、失焦和 Esc 关闭、设备操作、滑块和设置 |
| `AppSettings`、`SettingsService`、`Log`、`Strings` | `src/settings.rs`、`src/log.rs`、`src/strings.rs`、`build.rs` | 读取现有 PascalCase JSON、原子替换、旧目录迁移、日志轮换和双语文案 |
| 图标、翻译脚本和 NuGet 构建 | `examples/generate-icons.rs`、`build.rs`、Cargo | 可重新生成原尺寸的全部图标，构建从两个 RESW 文件读取翻译并嵌入 EXE |

## 行为细节

- 手动断开后会抑制该设备的自动重连。后台连接失败时静默退避，等待时间从 10 秒开始，最高 120 秒。重新打开刚关闭的连接前等待约 2 秒。
- 命令行名称片段需要唯一匹配。等待发现的连接请求在设备出现时执行。无参数首次启动时仅驻留托盘，再次无参数启动会打开面板。`--background` 保持后台模式。
- 第二个进程通过 `WM_COPYDATA` 发送已解析的参数数组，带空格、引号和中文的设备名称可以完整到达主进程。新旧版本使用不同的单实例机制，升级时请先退出旧版。
- 面板和设置由 `windows-reactor` 创建原生 WinUI 3 控件。设置使用 Mica 背景，面板使用 Acrylic 背景。Win32 宿主继续负责单实例命令转发，托盘面板使用底层窗口事件处理失焦。
- 桌面通知通过当前用户的开始菜单快捷方式和 `soundbridge-toast` 协议激活应用。设备操作沿用旧版 SHA-256 标签，通知中的断开操作可以在设备枚举完成前到达。
- 设备名称用 Unicode 小写形式匹配。个别语言中的大小写等价关系可能与旧版依赖当前区域设置的比较不同。

## 验证范围

旧仓库没有自动化测试。迁移后的测试覆盖以下原有行为。

| 行为 | 验证 |
|---|---|
| 命令行、设备查找与重试 | 对照旧版解析结果，测试开关边界、精确匹配、歧义、手动抑制和退避上限 |
| 配置与资源 | 实际迁移临时目录中的旧 JSON，保存后重新读取，检查损坏文件回退、翻译和 XML 转义 |
| 系统集成 | 创建并重新读取真实 Windows 快捷方式，核对通知身份，验证托盘提示、通知文本和登录项命令 |
| 界面操作 | Windows 桌面验证托盘注册、打开和收起。通过 UI Automation 验证原生复选框、音量滑块、静音、主题和设置滚动 |
| 单实例和生命周期 | 两个独立进程传递 Unicode、引号和空参数，检查后台启动和退出后的会话文件 |
| 图标 | 将 Rust 生成的 6 个 PNG/ICO 文件与原资产逐字节比较 |

WinUI 3 迁移已验证 x64 发布构建、格式检查、Clippy 和包含桌面集成测试的测试套件。手机实际播放、音量回滚、UAC 修改及通知中心点击仍需人工验证。
