# Windows 试用版

桌面端和命令行都能在 Windows 上用了，要 Windows 10 1809 或更高版本，Intel、AMD、ARM 芯片都行。叫试用版，是因为本页写到的都做到了，但试过的电脑比 Imbo 其他部分少。

## 装桌面端

下载安装包：[Intel 或 AMD 芯片](https://github.com/imbo-dev/imbo/releases/latest/download/Imbo-windows-x86_64.exe) · [ARM 芯片](https://github.com/imbo-dev/imbo/releases/latest/download/Imbo-windows-aarch64.exe)。

安装包还没有签名，打开前 Windows 会拦几次：

1. 在 Edge 的下载列表里，鼠标移到它上面，点「…」，选「保留」；弹出的卡片上，点「删除」旁边的小箭头，选「仍然保留」。
2. 双击打开，出来蓝框，先点「更多信息」，再点「仍要运行」。

它只给你这个账户装，不要管理员权限，装在 `%LOCALAPPDATA%\Programs\Imbo`，装完自己打开。用邮箱收到的验证码登录，再接上你用的编程工具。命令行它自己带着，放在 `%USERPROFILE%\.local\bin`。想在 PowerShell 里直接打 `imbo`，把下面那行安装命令运行一次，它会把这个文件夹加进 PATH。

## 只装命令行

在 PowerShell 里：

```powershell
irm https://imbo.dev/install.ps1 | iex
```

它把 `imbo.exe` 和 `imbo-background.exe` 放进 `%USERPROFILE%\.local\bin`，把这个文件夹加进 PATH，然后运行 `imbo setup`：用邮箱收到的验证码登录，建一条让 Imbo 保持在线的计划任务，再接上它找到的编程工具。连自己架的服务器：

```powershell
$env:IMBO_SETUP_ARGS = '--server https://imbo.example.com'; irm https://imbo.dev/install.ps1 | iex
```

`imbo --version` 打印的是 `imbo <版本号> Windows preview`，一眼就看得出手里是哪一种。

## 智能应用控制

Windows 11 开着「智能应用控制」的话，桌面端和命令行都装不了：Windows 会拦下来，没有放行的键，安装命令停在 `Smart App Control in Windows blocked imbo.exe`。开没开，看 Windows 安全中心 › 应用和浏览器控制 › 智能应用控制设置。先装好桌面端、后来才打开它的，桌面端照样能开，但更新不了。

## 能做什么

Mac 桌面端能做的，Windows 桌面端也能做：聊天、查找、看图和放视频、点头、看所有电脑上的会话、点开 `imbo://` 链接、深浅色。关掉窗口，它留在托盘里。通知上可以直接回复。它自己更新。Mac 上按 ⌘ 的快捷键，这里按 Ctrl，比如查找是 Ctrl+K。

命令行的命令和 macOS、Linux 上一样：收发消息、联系人、群、频道、话题、临时群、文件、程序派的活、`imbo update` 和 `imbo uninstall`。

在手机上点头是通的：窗口里的会话等着，卡片到手机上，点「同意」或「不同意」决定它做不做。从手机开新会话也是通的，先运行一次 `imbo spawn on`。

眼下接三种编程工具：Claude Code、Codex 和 Antigravity 的 App。别的工具里的会话照样带着各自的标记显示出来，只是 Windows 上 Imbo 还不接它们，Antigravity 的命令行 `agy` 也在内。Claude Code 和 Codex 我们试过的是命令行；装在 Claude、ChatGPT 这些 App 里的，和编辑器里的扩展，还没试过。

## WSL 2

在 WSL 2 里跑的 agent，里面也要装一个 Imbo。在 Linux 窗口里用 Linux 那行安装命令：

```sh
curl -fsSL https://imbo.dev/install | sh
```

关掉 WSL 的最后一个窗口，约 15 秒后 WSL 就整个停掉，Imbo 跟着离线。想让它一直在线：

1. 在开始菜单里打开 WSL Settings，打开「可选功能」里的「让 WSL 保持运行」，再点「立即关闭 WSL」。没有这个开关的话，先运行 `wsl --update`。
2. 开一次 Linux 窗口，开完可以关掉。以后每次重启 Windows，也这样开一次。

## 和 macOS、Linux 不一样的地方

- **看苹果手机拍的 HEIC 照片，要先从微软商店装两样东西**：HEIF 图像扩展，免费；HEVC 视频扩展，收费。
- **从手机结束会话，只对 Imbo 自己开的那些管用。** 你在窗口里自己开的会话会接着跑，手机上会让你去那台电脑上结束。Windows 没有办法请一个控制台程序自己关掉。
- **删程序之前，先关掉开着的会话。** `imbo uninstall` 停掉后台、让这台电脑退出登录，然后打印一条删程序和 `~/.imbo` 的命令。Windows 不让删正在运行的程序，而开着的 Claude Code、Codex 会话正把 `imbo.exe` 当 MCP 服务器跑着。
- **`imbo update` 走系统设置里的代理**，和安装脚本一样；你自己设了 `http_proxy`、`https_proxy` 就听你的。Imbo 自己连服务器不走代理，哪个系统上都是。

## 怎么卸载

1. 在桌面端的「设置 › 账号」里退出登录，勾上「同时清掉这台设备上的聊天记录」。
2. 在 Windows 的「设置 › 应用 › 安装的应用」里卸载 Imbo。命令行是桌面端带来的话，最多过 10 分钟，后台会自己断开接着的编程工具，然后停掉。
3. 命令行也要删的，关掉开着的会话，在 PowerShell 里运行 `& "$HOME\.local\bin\imbo.exe" uninstall`，再运行它打印的那条命令。

## 在哪些电脑上试过

- **桌面端**：在 ARM 芯片的 Windows 11 上试过安装、登录、聊天、看图、放视频、通知和自己更新。在 Intel 或 AMD 芯片的 Windows Server 2025 上，只试过安装、打开、更新和卸载。
- **命令行**：在 ARM 芯片的 Windows 11 上、Intel 和 AMD 芯片的 Windows Server 2025 上，「能做什么」里写的都试过。
- **Antigravity 的 App** 2.43.1：在 Intel 芯片的 Windows Server 2025 上，试过接上、两头收发、重开和断开。
- **WSL 2 里**：在 Windows Server 2025 上的 Ubuntu 26.04 里，试过安装、收发消息和文件、接 Claude Code。

还没试过的：Windows 10、Intel 或 AMD 芯片上的 Windows 11。

在你的电脑上出了毛病，写信到 support@imbo.dev。
