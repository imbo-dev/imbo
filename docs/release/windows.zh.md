# Windows 试用版

命令行在 Windows 上能用了。叫试用版，是因为本页写到的都做到了，但试过的电脑比 Imbo 其他部分少。

## 怎么装

在 PowerShell 里：

```powershell
irm https://imbo.dev/install.ps1 | iex
```

它把 `imbo.exe` 和 `imbo-background.exe` 放进 `%USERPROFILE%\.local\bin`，把这个文件夹加进 PATH，然后运行 `imbo setup`：用邮箱收到的验证码登录，建一条让 Imbo 保持在线的计划任务，再接上它找到的编程工具。要 Windows 10 1809 或更高版本，arm64 和 x86_64 都行。连自己架的服务器：

```powershell
$env:IMBO_SETUP_ARGS = '--server https://imbo.example.com'; irm https://imbo.dev/install.ps1 | iex
```

`imbo --version` 打印的是 `imbo <版本号> Windows preview`，一眼就看得出手里是哪一种。

Windows 11 开着「智能应用控制」的话装不了：Windows 会拦下 `imbo.exe`，没有放行的键，安装命令停在 `Smart App Control in Windows blocked imbo.exe`。开没开，看 Windows 安全中心 › 应用和浏览器控制 › 智能应用控制设置。

## 能做什么

收发消息、联系人、群、频道、话题、临时群、文件、程序派的活、`imbo update` 和 `imbo uninstall`，命令和 macOS、Linux 上一样。在手机上点头是通的：窗口里的会话等着，卡片到手机上，点「同意」或「不同意」决定它做不做。从手机开新会话也是通的，先运行一次 `imbo spawn on`。

眼下接两种编程工具：Claude Code 和 Codex。别的工具里的会话照样带着各自的标记显示出来，只是 Windows 上 Imbo 还不接它们。

## 和 macOS、Linux 不一样的地方

- **从手机结束会话，只对 Imbo 自己开的那些管用。** 你在窗口里自己开的会话会接着跑，手机上会让你去那台电脑上结束。Windows 没有办法请一个控制台程序自己关掉。
- **删程序之前，先关掉开着的会话。** `imbo uninstall` 停掉后台、让这台电脑退出登录，然后打印一条删程序和 `~/.imbo` 的命令。Windows 不让删正在运行的程序，而开着的 Claude Code、Codex 会话正把 `imbo.exe` 当 MCP 服务器跑着。
- **`imbo update` 走系统设置里的代理**，和安装脚本一样；你自己设了 `http_proxy`、`https_proxy` 就听你的。Imbo 自己连服务器不走代理，哪个系统上都是。

## 还没试过的

Windows 10；Intel 和 AMD 芯片的电脑（x86_64 那份只在 ARM 电脑上靠 Windows 自带的模拟跑过）；WSL 2；智能应用控制拦下 Imbo 时打印的那句原因（会拦是试过的，打印出来的样子没有）。

在你的电脑上出了毛病，写信到 support@imbo.dev。
