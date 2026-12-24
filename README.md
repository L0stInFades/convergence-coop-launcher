# 联机法魂二合一 Launcher

一个 EXE，一键启动《艾尔登法环》的 **The Convergence（法魂）＋ Seamless Co-op（无缝联机）**。它会自己找到 mod，把容易出错的每一步都查过，再带你进游戏。

**[下载最新版](https://github.com/L0stInFades/convergence-coop-launcher/releases/latest)** · [English](#english)

![主菜单](docs/menu.webp)

| 启动进度沿着徽记的弧线点亮 | 联机密码、规则和画面增强都在这里 |
| --- | --- |
| ![启动](docs/launch.webp) | ![设置](docs/settings.webp) |

## 开始使用

1. 在 Steam 装好《艾尔登法环》和「黄金树幽影」DLC。
2. 装好法魂：[Nexus Mods](https://www.nexusmods.com/eldenring/mods/3419)。装完会有一个 `ConvergenceER` 文件夹。
3. 想联机，再下载[无缝联机](https://github.com/yuiamoroll/EldenRingSeamlessCoopRelease/releases/latest)，把里面的 `SeamlessCoop` 文件夹放进 `ConvergenceER`。
4. 下载本启动器，放在哪里都行，双击运行。
5. 在「设置」里填联机密码，和朋友填一样的；大家的法魂和无缝联机也要是同一个版本。

需要 64 位 Windows 10（1703）或更新的系统，不需要管理员权限。程序没有数字签名，第一次运行时 Windows 可能会拦一下，点「更多信息 › 仍要运行」。

在这套版本上实机跑通过：法环 1.17.2、法魂 3.0.4.1、无缝联机 2.0.3、me3 0.13.0。换了别的版本，启动器会先问你，再按你现有的文件记录一次，以后照着核对。

## 导出存档

主菜单里的「导出存档」，按一下就好。第一次会问存到哪里，U 盘、桌面或者任意文件夹，以后不再问。

![导出存档](docs/export.webp)

- **带走全部**：原版、无缝联机、法魂单人和联机，连同游戏自己留的 `.bak`，都在一个压缩包里。没有角色的空存档不带，免得还原时盖掉真的。
- **名字就说明白了**：`法环存档 2026-12-24 22.38 褪色者 Lv128.zip`。时间是游戏最后一次存档的时刻，不是点按钮的时刻，两台电脑上谁的进度更新，看名字就知道。进度没变，再导出一次也不会多出一份。
- **进去的和出来的都验过**：每份存档先过一遍游戏自己的校验，正好碰上游戏在写就重读，本来就坏的会照原样放进去并告诉你是哪份；写完再绕过系统缓存，从盘上逐字节读回来比对，全部一致才改成正式的文件名。快坏的、虚标容量的 U 盘，在这一步就会露馅。
- **不碰原件**：只读取，不改动也不锁住存档，游戏开着也能导出。以前导出的文件从不覆盖。
- **U 盘来去自如**：没插就等着，插上自动开始；中途拔了，插回来自动重来；换了盘符也认得；写完会告诉你可以拔了。
- **快**：多个核心一起压。作者的电脑上，7 份存档共 203 MB，压成 15 MB、落盘、核对完，一共不到 0.3 秒。

还原：退出游戏，把压缩包里那个数字名字的文件夹放进 `%APPDATA%\EldenRing`，压缩包里也附了一份说明。存档跟着 Steam 账号走，换了账号读不出来。

## 它替你查什么

| 步骤 | 做的事 |
| --- | --- |
| 游戏 | 从 Steam 库里找到法环；正在更新、版本对不上、被设成管理员运行，都会先说清楚。游戏已经开着就不重复启动，更不会强行关掉它 |
| Steam | 没开就打开，等到登录完成 |
| 文件 | 核对全部 mod 文件齐不齐、大小对不对；程序和规则文件每次都验哈希，并在启动期间锁住，不让人掉包。「校验文件」会逐字节全查一遍 |
| 存档 | 启动前先在本机备份，保留最近 10 份；确保法魂不会写进原版存档 |
| 注入 | 盯着 me3 的进程，直到每个 mod 的 DLL 都确实进了游戏 |
| 进入 | 看到游戏窗口才算成功；失败时说明原因，给出日志和下一步 |

## 怎么自动找到 mod

不遍历文件夹。先问那些本来就知道答案的地方，几毫秒就有结果：

1. 启动器自己就放在法魂文件夹里，那就是它；
2. 上次用过的位置。记的是 NTFS 的文件编号，文件夹改了名、挪了地方也跟得上；
3. me3 的日志，里面写着每次游戏的完整路径；
4. 各盘根目录、`Games`、`Mods`、Steam 库、下载、桌面、文档里的 `ConvergenceER`。

都没有，才去问磁盘。法魂有四千多个文件，在 NTFS 的主文件表里必然占着一大片记录。启动器按黄金分割均匀地抽取记录号，直接问系统「这个文件在哪」，只要抽中其中任何一个，就能顺着路径找回根目录。文件夹叫什么、埋多深都无所谓，不读文件内容，也不需要管理员权限。

在作者的电脑上，这一步在装有法魂的盘上最多问 13 个文件，约 1.3 毫秒；要确认一个盘上没有，需要 0.3 到 0.9 秒。实在找不到，或者磁盘不是 NTFS，可以手动指给它看。

## 可选：ERSS 画面增强

[ERSS](https://www.patreon.com/posts/125972766) 是 huutaiii 制作的画面 mod，给法环加上 DLSS、FSR、XeSS 超分辨率和帧生成。**默认关闭**，不开它，启动过程没有任何不同。

作者只在自己的 Patreon 页面发布，免费版注册后就能下载，所以启动器不附带它，也不会替你下载：

1. 「设置 › 画面增强」，打开下载页面，下载形如 `ERSS-v6.2.1-Release.7z` 的压缩包；
2. 不用解压，切回启动器，它会自动认出来，点「安装并开启」；
3. 进游戏后按 <kbd>Home</kbd> 打开 ERSS 的菜单。

- 它装在 `ConvergenceER\ERSS-版本号` 里，游戏目录不动；由 me3 排在最后加载，并标为可选，加载失败也不影响法魂和联机。
- 只影响自己的画面，同伴不用装。
- 用帧生成，建议先在 Windows 的图形设置里打开「硬件加速 GPU 计划」。
- 开着它闪退，启动器会问你要不要先不带它试一次。
- 更新：下载新版后，把开关关掉再打开。想退回旧版，删掉新版的文件夹就行。
- 已经装在游戏目录里的 ERSS 会自己加载，启动器认得出来，不会加载第二遍。

开关、安装、加载失败、闪退这些情况都有自动化测试；压缩格式用真正的 7-Zip 验证过；载入和失败兜底也用替身 DLL 在真游戏里走通了。但 ERSS 本体要登录才能下载，**还没有用真正的 ERSS 实测**，遇到问题欢迎反馈。

## 数据放在哪

`%LOCALAPPDATA%\ConvergenceCoopLauncher`：存档备份在 `saves`，日志是 `launcher.log` 和 `logs`，其余是记住的位置、开关和文件记录。删掉它等于恢复初始状态，备份也会一起删掉。

启动器不联网，不收集任何信息；只有你点「下载」之类的按钮时，才会用浏览器打开对应的网页。

## 从源码构建

需要 Rust 的 `x86_64-pc-windows-gnu` 工具链，并且 `PATH` 里有 MinGW-w64（`gcc`、`windres`）和 LLVM 的 `ld.lld`。源码所在的路径不能有空格，否则 `gcc` 把参数交给 `ld.lld` 时会拆错：

```
cargo build --release
cargo test
```

`cargo test` 会在临时目录里搭一套假的 Steam 库、me3 和游戏，用真实的进程把整条启动链路连同各种故障跑一遍，不会碰你真正的游戏。改了界面文字后，要用 `tools/fonts.py` 重新裁剪字体。

代码分两层：`src/engine` 是启动链路，不依赖界面；`src/ui` 是用 Direct3D 11 和 Direct2D 画的界面。`assets/baseline.txt` 是上面那套版本的文件清单。

## 致谢与声明

- [The Convergence](https://www.nexusmods.com/eldenring/mods/3419)，法魂
- [Seamless Co-op](https://www.nexusmods.com/eldenring/mods/510)，无缝联机
- [me3](https://github.com/garyttierney/me3)，mod 加载器
- [ERSS](https://www.patreon.com/posts/125972766)，超分辨率与帧生成
- [ConvergenceER_CN](https://github.com/soarqin/ConvergenceER_CN)，法魂简体中文翻译

这是玩家自制的非官方工具，与 FromSoftware、万代南梦宫及上述 mod 的作者没有关系。仓库和发行包里没有任何 mod、游戏文件或翻译文本；标题画面读自你自己装的法魂，截图里的美术版权归原作者所有。

代码以 [MIT](LICENSE) 许可证发布，内嵌字体和用到的开源库见 [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)。

## English

A single native EXE that starts ELDEN RING with **The Convergence** and **Seamless Co-op**. The interface is in Simplified Chinese.

- Finds the mod by itself: next to the launcher, where it was last time (followed by NTFS file id when renamed or moved), in me3's logs, in the usual folders, and finally by sampling the NTFS file table, which takes milliseconds and never walks a folder.
- Checks every step: game version, Steam login, hashes of everything that gets executed, a save backup, and that each mod DLL really is loaded in the game.
- Exports every save to one ZIP with a single key press. Saves are checked against the game's own checksums, the archive is read back from the disk past the cache, and an export waits for its memory stick to be plugged in.
- Optional [ERSS](https://www.patreon.com/posts/125972766) support (DLSS / FSR / XeSS and frame generation), off by default. Download it yourself; the launcher recognises the archive and has me3 load it last, as an optional native.
- Contains no mods, game files or translations, and makes no network connections.

Build with the `x86_64-pc-windows-gnu` Rust toolchain, MinGW-w64 and LLVM's `ld.lld` on `PATH`, from a path without spaces: `cargo build --release`. Unofficial; not affiliated with FromSoftware, Bandai Namco or the mod authors.
