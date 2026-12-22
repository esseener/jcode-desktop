# oiio 维护说明

oiio 桌面端基于 JCode Desktop（MIT）。内核继续跟随 JCode 上游，桌面层由本仓库维护。

## 仓库职责

- `../jcode`：内核（CLI、server、共享 crates）。`origin` 为个人 fork，`upstream` 为 `1jehuang/jcode`。
- `jcode-desktop`（本仓库）：oiio 桌面端。通过 `../../../jcode/crates/*` path 依赖内核 crates，运行期启动 `jcode.exe` 与 `jcode-harness-api-bridge.exe`。

## 内核更新流程

1. 在 `../jcode` 拉取上游并合并到内核分支：
   ```powershell
   git -C "..\jcode" fetch upstream
   git -C "..\jcode" merge upstream/master
   ```
2. 若桌面编译报错，按上游新 API 调整 `jcode-desktop` 中的调用点（破坏性变更只在此处适配，不改内核公开行为）。
3. 在 `jcode-desktop` 编译验证与测试：
   ```powershell
   cargo check --config "build.rustc-wrapper=''" --manifest-path Cargo.toml -p jcode-desktop-ui
   ```

## 打包（便携版 + 安装包）

```powershell
pwsh scripts/package-windows-cn.ps1 -Version 0.8.3-cn.3
```

- 产物在 `dist/windows-cn/`：`oiio-<version>-windows-x86_64.zip`、`oiio-<version>-windows-x86_64-cn-setup.exe`、`SHA256SUMS-windows`、`latest.json`。
- 本次只改桌面层时可复用旧内核包，避免重编引擎：
  ```powershell
  pwsh scripts/package-windows-cn.ps1 -Version <ver> -ReuseEngineZip <旧 zip>
  ```
- 引擎文件名保持 `jcode.exe`、`jcode-harness-api-bridge.exe`、`jcode-weixin-bridge.exe`，不随品牌改名。

## oiio 默认行为

- 严格编排：`%USERPROFILE%\.jcode\swarm-prompt.md`（安装后首次需写入/保留该文件；仓库中的模板见 `docs/oiio-swarm-prompt.md`）。
- 单会话阅读列宽 860px，多会话保持原生 1120px/自适应。
- 只使用 Glass 调色板（低高亮、透明表面）。
