# claude-profiles

**Claude 桌面版多账号 / 多开启动器（macOS）** · Multiple Claude Desktop accounts on one Mac

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Platform: macOS 12+](https://img.shields.io/badge/platform-macOS%2012%2B-lightgrey.svg)
![Rust 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)

[中文](#它做什么) · [English](#english)

在一台 Mac 上同时登录、同时运行多个账号的 Claude 桌面版（比如个人账号和工作账号），不用来回退出登录。
每个账号一个 **profile**，各有自己的登录状态、自己的 Dock 图标、自己颜色的窗口边框。
纯 Rust，不联网，不要 sudo，不要任何隐私权限。

**非官方项目，与 Anthropic 无关。** 它不修改 Claude 应用本身，只是带着不同的数据目录参数去启动它的副本。

![两个 profile 的窗口各有自己颜色的边框和名字标签](assets/borders.png)

## 它做什么

- **账号隔离**：每个 profile 用自己的数据目录启动 Claude（`--user-data-dir`），登录状态互不相干。
- **每个 profile 一个 Dock 图标**：生成一个小的包装应用，拖进 Dock 就行。点一下，没在运行就启动，在运行就切到前台。
- **有管理界面**：一个窗口里看所有 profile，新建、打开、换颜色、删除都能点（界面是英文的），不想用可以只用命令行。
- **看得出哪个是哪个**：窗口边框、边框上沿的名字标签、菜单栏里的一个小图标（Claude 自己的标志，和系统图标一个颜色），都可以单独关掉。
  程序坞和 Cmd-Tab 里，每个 profile 的 Claude 图标右下角带一个它的颜色的圆点（给副本设的自定义图标，不动包里的内容，官方签名还在；换了颜色下次打开生效）。
- **不会开错账号**：启动后确认 Claude 真的用上了这个 profile 的数据目录，没用上就结束它；后台助手会拦下
  “不带参数就被启动的副本”（比如直接点了副本自己的图标、登录时系统恢复应用），按正确的方式重开。
- **跟着原版更新**：副本的自更新是关掉的；原版更新之后，下次启动 profile 时自动重新克隆。
  `check` 命令会检查关闭自更新有没有失效。
- **链接送对地方**：可选的链接路由接管 `claude://`（登录回调之类），只有一个 Claude 在运行就直接给它，
  有好几个就问你。

<img src="assets/chooser.png" alt="有几个 Claude 在运行时，问链接交给哪一个" width="260">

## 要求

- macOS 12 或更新（开发和测试是在 macOS 27、Apple 芯片上做的）
- 已安装 Claude 桌面版，在 `/Applications/Claude.app`
- 编译需要 Rust 1.89 或更新

## 安装

```bash
git clone https://github.com/hongspell/claude-profiles.git
cd claude-profiles
cargo build --release
```

编出来两个程序：`target/release/claude-profiles`（命令行）和 `target/release/claude-profiles-ui`（边框、菜单栏项、
提示框）。**两个要放在同一个目录里**，比如：

```bash
mkdir -p ~/.local/bin
cp target/release/claude-profiles target/release/claude-profiles-ui ~/.local/bin/
```

以后更新时**先删掉旧的再拷**（`rm ~/.local/bin/claude-profiles ~/.local/bin/claude-profiles-ui`）：
直接覆盖一个正在用的程序文件，系统会认为它的签名失效，一运行就被杀掉。

## 用法

### 管理界面

```bash
claude-profiles manager install
```

会在 `~/Applications/Claude Profiles/` 里生成 `Claude Profiles.app`，双击打开（也可以拖进 Dock）。
左边是 profile 列表，右边是选中那个的状态、两张用量卡片，下面是这个账号最近 30 天用 Claude Code 的情况；
最底下一行小字是版本、占用大小和创建日期。

颜色、三个显示开关、快捷键和数据目录收在 **Settings** 那一行里：收着的时候右边写着现在设的是什么，点一下往上展开，再点收回去。
展开后旁边一小块预览照着现在的设置画出窗口边框、名字标签和菜单栏徽标的样子。
这个账号 30 天里一次 Claude Code 都没用过的话，那两张卡片换成一句话，Settings 紧跟在它下面。
列表末尾的 **New profile** 新建，**Open / Bring to Front** 启动或切到前台，**Quit** 请它退出，**Delete profile…** 删除（可以选连数据一起删）。

- **用量**：5 小时额度和每周额度各用了百分之几、还有多久重置。数字是 Claude 自己记在数据目录里的，这里只是读出来（不联网），
  所以写着“多久以前的数”；没登录过的 profile 没有。那份数太旧、重置时间已经过了的话，会写 `reset since`（之后已经重置过），
  每周额度还会按 7 天一轮推算下一次（带 `~` 的是推算值）。
  卡片上还有一句预测：照这个周期到目前为止的平均速度，到重置时大约用到多少（`on pace for 62%`），
  或者会提前多久用完（`full ~1 d 18 h early`）；刻度上淡淡亮着的几格是同一个意思。
- **哪个账号余量多**：侧栏每个 profile 右边写着它两个额度里用得多的那个百分数；有两个以上账号有数的时候，
  余量最多的那个写得醒目，选中它时标题下多一个 `Most headroom`。
- **快捷键**：点 **Record** 再按一组键（字母、数字、空格要带 `⌘` `⌃` `⌥` 之一，`F1`–`F12` 可以单独用），
  以后在任何程序里按它，都把这个 profile 的 Claude 切到前台。只在它运行着的时候管用；不需要任何隐私权限。
不装它也行，下面的命令做的是同样的事；`claude-profiles manager` 可以不装直接打开窗口。

用量底下的两张卡片是选中的那个 profile 的账号最近 30 天用 Claude Code 的情况，用它自己的颜色画：**Claude Code** 是在手时长、提问数、会话数、输出的 token，和每天一根的柱子；
**When you work** 是星期几的几点钟有会话在手上的热力图，右边是用得最多的三个模型。完整的统计见下面。

![管理界面](assets/manager.png)

<img src="assets/manager-settings.png" alt="管理界面：展开设置" width="440">

不管开着几个 profile，菜单栏里只有一个小图标（用的是 Claude 自带的菜单栏标志，颜色跟系统菜单栏走；读不到时退回成一个写着名字首字的小框）。它由先开的那个 profile 放，那个退出后下一个开着的在半分钟内接手。
**点它**出一个面板：最上面是放图标的那个 profile 和它的提示；中间列出所有账号——各自五小时和每周额度用了多少、多久后重置（照现在的速度撑不到重置就写早多久用完）、这份数是多久之前的，余量最多的那个加粗，**点哪个账号就切到哪个**（没开着就把它开起来）；
下面是边框和名字标签的开关、切到前台、打开管理窗口和退出。用量是 Claude 自己存在本机的那份，本工具不联网去问。

<img src="assets/menu.png" alt="菜单栏徽标点开的面板" width="272">

### 统计

管理窗口侧栏右下角的 **Statistics**（或 `⌘T`）打开统计窗口，看本机 Claude Code 会话（桌面版的 Code 页、命令行、编辑器插件）的用量。分三页，右上角选时间段（今天、7 天、30 天、全部），页签那一行的右边选看谁的：**All** 是全部加起来，后面每个账号一个，点了就只看它的：

- **Overview**：提问数、会话数、输出和输入的 token、缓存命中、在手时长；每天（今天是每小时）的走势，按账号的颜色叠起来，可以换成看输入、提问数或时长；各个账号、各个模型各占多少。
- **Activity**：星期几的几点钟在干活的热力图；同时开着 1、2、3、4 个以上会话各有多久；每个 profile 的套餐额度（每周的和五小时的）是怎么涨上去的。
- **Projects**：各个项目用了多少、在手多久；最近的会话（哪个账号、哪个项目和分支、什么时候、多久、几次提问、写了多少）。

<img src="assets/stats-overview.png" alt="统计：总览" width="520">
<img src="assets/stats-activity.png" alt="统计：活动" width="520">
<img src="assets/stats-projects.png" alt="统计：项目" width="520">

数是从哪来的、怎么算的：

- 只读 `~/.claude/projects` 下的会话记录（设了 `CLAUDE_CONFIG_DIR` 就读那里），不联网、不上传。头一回要把所有记录读一遍（几个 G 的话十秒左右），之后只读新长出来的部分；记的账在 `~/Library/Application Support/claude-profiles/stats.index`，删掉它就是重记。
- **只有 Claude Code 的会话**。普通聊天用了多少 token，本机没有记录。
- **算在哪个账号头上**：统计是按账号分的。桌面版记着每个数据目录里登的是哪个账号、开过哪些会话；同一个账号在这台机器上别的 Claude 数据目录里开的会话（没用 profile 开的那个 Claude、别的启动器建的 `~/Library/Application Support/Claude-*`，只读它们的会话清单）也算给登着这个账号的 profile。新一些的记录里还带着账号的一个记号，同一个记号的会话（比如同一账号在命令行里开的）也算过去。不在任何 profile 里的账号列成 Other account，老记录里看不出账号的列成 Unattributed。
- **在手时长**：一轮问答之后 10 分钟内算这个会话“在手上”；至少一个会话在手的时间合起来是 Active time，同时两个以上在手的占比是 In parallel。
- **额度曲线**从装上这个版本、profile 开着的时候才开始记（记在各 profile 目录下的 `limits`），之前的没有。
- 不算钱：订阅不是按 token 付费的。
- 键盘：`1` `2` `3` 换页，`←` `→` 换时间段。

键盘和辅助功能：

- 管理窗口里 `↑` `↓` 换选中的 profile，`↩` 打开，`⌘N` 新建，`⌘O` 打开，`⇧⌘R` 在 Finder 里显示数据目录，`⌘⌫` 删除；
  系统开了“键盘导航”的话，`Tab` 能走到每一行、每个色块、每个开关和按钮，`空格` 等于点它。profile 多了列表自己能滚。
- 菜单栏面板打开后 `↑` `↓` 换行，`↩` 或 `空格` 等于点它，`Esc` 收起。
- 每个能点的东西都是真的按钮，VoiceOver 念得出它是什么、开着没有；画出来的字（版本、数据目录、提示）也报给了辅助功能。
- 跟着“系统设置 › 辅助功能 › 显示”走：**降低透明度**时表面不透（滑块停用），**增强对比度**时细线和次要的字加重，
  **减少动态效果**时不做淡入淡出和滑动过渡。

### 建一个 profile 并启动

```bash
claude-profiles profile create 工作
```

它会克隆一份 Claude（APFS 上是写时复制，几乎不占磁盘）、建好数据目录、关掉这份副本的自更新，并在
`~/Applications/Claude Profiles/` 里生成 `工作.app`。**把这个应用拖进 Dock**，以后点它就行。

也可以从命令行启动：

```bash
claude-profiles launch 工作
```

第一次启动后在里面登录这个 profile 要用的账号。名字可以用中文、字母、数字、空格。

### 常用命令

| 命令 | 作用 |
|---|---|
| `profile create <name>` | 建一个 profile；已有同名的就补齐并重新生成包装应用 |
| `profile list` | 列出所有 profile：副本版本、有没有数据、在不在运行 |
| `profile show <name>` | 看外观设置 |
| `profile set <name> color <#rrggbb\|name>` | 改颜色。名字：coral indigo teal amber purple rose sky green |
| `profile set <name> border\|label\|menu on\|off` | 开关边框、名字标签、菜单栏项 |
| `profile set <name> width 1-10` | 边框粗细 |
| `profile set <name> shortcut <keys>\|none` | 全局快捷键，比如 `ctrl+opt+1`、`cmd+shift+f5`；`none` 清掉 |
| `profile delete <name> [--with-data]` | 删包装应用和副本；加 `--with-data` 连数据（登录状态）一起删 |
| `launch <name>` | 启动；已在运行就只切到前台 |
| `plan <name>` | 演练：现在启动会怎么处理（只看不做） |
| `check` | 检查关闭自更新有没有失效、有没有该拦而没拦的副本在跑 |
| `helper install \| uninstall \| status` | 后台助手（登录时启动，拦下不带参数启动的副本） |
| `router install \| uninstall \| status` | 链接路由（接管 `claude://`） |
| `manager [install \| uninstall]` | 管理界面：不带参数直接打开窗口；`install` 生成 `Claude Profiles.app` |

改外观设置对正在运行的 profile 立即生效。

### 建议装上后台助手

```bash
claude-profiles helper install
```

副本要是不带参数就被启动，会去用默认数据目录，也就是原版那个账号的数据。后台助手发现这样的进程就结束它，
再按正确的方式重开那个 profile。它常驻内存约 2.5 MB，平时睡着不占 CPU。

### 链接路由（可选）

```bash
claude-profiles router install
```

之后系统把 `claude://` 链接交给路由，由它转给正确的 Claude：

- 只有一个 Claude 在运行：直接给它
- 有好几个：弹框问，默认选最近用的那个
- 一个都没在运行：只建了一个 profile 就启动它，建了好几个就问启动哪个

Claude 每次启动都会把 `claude://` 设回它自己；经 claude-profiles 启动的，监护进程会在它起来之后替路由拿回来。
`router uninstall` 会把链接还给装之前的处理者。如果你同时在用别的同类工具（它也会抢这个协议），请只留一个。

### 重新编译之后

包装应用和后台助手里各有一份程序的拷贝。更新了程序，要重新生成它们才会用上新的：

```bash
claude-profiles profile create <name>   # 每个 profile 各跑一次，数据不受影响
claude-profiles helper install
claude-profiles manager install         # 装了管理界面的话
claude-profiles router install          # 装了路由的话
```

### 全部卸掉

```bash
claude-profiles helper uninstall
claude-profiles router uninstall
claude-profiles manager uninstall
claude-profiles profile delete <name> --with-data    # 每个 profile
```

## 它怎么工作

```
Dock 里的包装应用 ──▶ 监护进程 ──▶ Claude 的副本 --user-data-dir=<这个 profile 的数据目录>
   (点一下就退出)      │  拿锁：一个 profile 同时只有一个实例
                       │  原版更新了就重新克隆副本
                       │  确认数据目录真的生效，否则结束它
                       │  Claude 自己重启时跟过去
                       ├─▶ 界面进程：边框、名字标签、菜单栏项（单独的进程，出问题就退出，不拖累别的）
                       └─ 等 Claude 退出，自己也退出
```

- **副本**只是为了让系统把它当成另一个应用（有自己的 Dock 图标和窗口）。隔离账号靠的是数据目录参数。
- **监护进程和后台助手**是常驻的，所以它们所在的程序只依赖 libc，一个窗口都不建，各占约 2.5 MB 内存。
- **边框**是另一个进程画的透明窗口。每个目标窗口只建一次，之后只移动、改大小，从不销毁重建；
  这个进程名下的窗口数超过上限就自己退出并停用边框。睡眠、锁屏时不碰窗口。
- **链接路由**平时不运行，系统有链接要递时才被起来，递完就退出。链接里可能有登录凭据，
  所以日志里只记去掉了参数的样子，也只递给验过签名的 Claude。

### 东西放在哪

| 位置 | 内容 |
|---|---|
| `~/Library/Application Support/claude-profiles/profiles/<name>/` | 这个 profile 的数据目录和设置 |
| `~/Library/Application Support/claude-profiles/Copies.noindex/` | 各 profile 的 Claude 副本 |
| `~/Library/Application Support/claude-profiles/logs/` | 各 profile 的日志；另有 `alerts.log`、`helper.log`、`router.log` |
| `~/Applications/Claude Profiles/` | 包装应用和路由应用 |
| `~/Library/LaunchAgents/local.claude-profiles.helper.plist` | 后台助手（装了才有） |

位置可以用环境变量换：`CLAUDE_PROFILES_ROOT`、`CLAUDE_PROFILES_APPS`、`CLAUDE_PROFILES_ORIGINAL`（原版 Claude 的路径）。

## 要知道的

- **Claude Code 的配置没有分开**：各 profile 和原版共用 `~/.claude`，也就共用同一份 Claude Code 命令行凭据。
- **钥匙串**：副本是原版的完整克隆，签名不变，所以能读写原版存在钥匙串里的条目；各账号的登录数据在各自的数据目录里。
- **边框**：窗口在动的时候边框是收起来的，停稳才出现；最多同时给 8 个窗口画；窗口上限被触发后要重开这个 profile 才恢复。
- **Cmd-Tab 和调度中心**里没有额外的标记，靠边框和名字标签区分。
- 没有试过的：浅色外观、多块屏幕、macOS 26 之前的系统。

## 隐私和安全

- 不联网、没有遥测、没有自更新、不用 sudo、不申请辅助功能或屏幕录制之类的权限。
- 生成的应用包用 ad-hoc 签名；副本保留原版的签名。
- 不修改 `/Applications/Claude.app`，也不读写别的账号的数据目录。

## 开发

```bash
cargo build --release
cargo test --release                                     # 单元测试
cargo build --release --examples                         # 假 Claude（端到端测试用）
cargo test --release --test e2e -- --include-ignored     # 端到端测试：会真的启动进程、在屏幕上开几个窗口
cargo clippy --release --all-targets -- -D warnings
```

端到端测试用的是一个假 Claude（`tests/support/fake_claude.rs`）和临时目录，不碰真的 Claude、
真的数据目录，也不改 `claude://` 由谁处理。

`claude-profiles probe …` 下面有一组只看不改的探测命令（进程、窗口、会话状态），排查问题时有用。

代码约定：`unsafe` 只出现在 `src/ffi.rs` 和 `src/ui/`；界面只用 [objc2](https://github.com/madsmtm/objc2) 系列 crate
直接调 AppKit；运行期代码不对系统调用的结果 `unwrap`。
除此之外只多一个纯 Rust 的 zstd 解码器（[ruzstd](https://github.com/KillingSpark/zstd-rs)），用来读 Claude 缓存里的重置时间。

## English

**claude-profiles** lets you stay signed in to several Claude Desktop accounts at once on one Mac — for example a
personal and a work account — and run them side by side instead of signing out and back in. It is a small,
dependency-light multi-account launcher and profile switcher written in Rust.

**Unofficial; not affiliated with Anthropic.** It never modifies the Claude app: it launches copies of it with a
separate `--user-data-dir` per profile. The manager window, the menu bar panel, the command-line
output and the logs are all in English.

### Features

- **Isolated accounts** – every profile has its own data directory, so sign-ins never mix.
- **One Dock icon per profile** – a tiny wrapper app you drag into the Dock; clicking it starts the profile or brings it to the front.
- **A manager window** – see every profile, create, open, quit, recolour and delete with a click (`claude-profiles manager install`).
  It also shows each profile's 5-hour and weekly usage and when each resets (read from Claude's own local files, no network), its size on disk and when it was created.
  With several accounts it shows which one has the most headroom, and each limit carries a forecast: where it will be at reset at the current pace, or how early it will run out.
- **A global shortcut per profile** – record a key combination in the manager (or `profile set <name> shortcut ctrl+opt+1`)
  and press it anywhere to bring that profile's Claude to the front. No privacy permission needed.
- **One menu bar icon** – however many profiles are open there is a single icon; click it for a panel listing every account's 5-hour and weekly usage, time to reset (or how early it will run out at the current pace) and the age of the data, with the roomiest account in bold. Click an account to switch to it (it is started if it is not running). Below are the border and label switches, Bring to Front and Quit.
- **Statistics** – a window (`⌘T`) with usage from the Claude Code sessions on this Mac, read from the local transcripts only: prompts, tokens, cache hit rate, time in hand and parallel sessions; a daily trend stacked by account; breakdowns by account, model and project, or one account at a time; a weekday-by-hour heat map (each profile's page in the manager shows its own account's last 30 days); recent sessions; and how each profile's plan limits filled up. No cost figures, nothing leaves the machine.
- **Tell windows apart** – a coloured window border, a name tag on the border and a native-looking menu bar icon (Claude's own tray glyph, read from the installed app) (each can be turned off). In the Dock and Cmd-Tab each profile's Claude icon carries a dot in the profile's colour.
- **No wrong-account launches** – after start-up it verifies that Claude really uses the profile's data directory;
  an optional background helper stops copies that were started without the argument (e.g. restored at login) and reopens them correctly.
- **Follows upstream updates** – self-update is disabled in the copies; when the original Claude is updated, the copy is re-cloned on the next launch.
- **Link routing (optional)** – takes over `claude://` links (such as sign-in callbacks) and hands them to the right running instance, asking when there are several.
- **Private by construction** – no network access, no telemetry, no sudo, no Accessibility or Screen Recording permission.

### Quick start

```bash
git clone https://github.com/hongspell/claude-profiles.git
cd claude-profiles
cargo build --release
mkdir -p ~/.local/bin
cp target/release/claude-profiles target/release/claude-profiles-ui ~/.local/bin/   # keep both in the same directory
claude-profiles manager install          # creates "Claude Profiles.app", the manager window; or use the commands below
claude-profiles profile create work      # clones Claude (copy-on-write) and creates "work.app"
claude-profiles launch work              # or drag ~/Applications/Claude Profiles/work.app into the Dock
claude-profiles helper install           # recommended: background helper
claude-profiles router install           # optional: claude:// link routing
```

When updating, delete the old binaries before copying the new ones (`rm ~/.local/bin/claude-profiles ~/.local/bin/claude-profiles-ui`):
overwriting a binary in place invalidates its ad-hoc signature and macOS kills it on launch.

Requires macOS 12 or later, Claude Desktop in `/Applications/Claude.app`, and Rust 1.89+ to build.
See the command table above for everything else (`profile list | show | set | delete`, `plan`, `check`).

### Keyboard and accessibility

- Manager window: `↑` `↓` change the selected profile, `↩` opens it, `⌘N` new profile, `⌘O` open, `⇧⌘R` show the data folder in Finder, `⌘⌫` delete. With Keyboard Navigation on, `Tab` reaches every row, swatch, switch and button, and `Space` presses it. The list scrolls when there are many profiles.
- Menu bar panel: `↑` `↓` move between rows, `↩` or `Space` presses the row, `Esc` closes the panel.
- Every clickable thing is a real button, so VoiceOver reads what it is and whether it is on; the drawn text (version, data folder, notices) is exposed to accessibility too.
- Follows System Settings › Accessibility › Display: **Increase Contrast** strengthens hairlines and secondary text, **Reduce Motion** turns off the fades and slides.

### Good to know

- Claude Code settings in `~/.claude` are shared by all profiles and the original app.
- Copies keep the original code signature, so they can read the original app's keychain items.
- Not tested: light appearance, multiple displays, macOS versions before 26.

## 许可

[MIT](LICENSE)
