# ============================================================================
# Jcode 桌面端（中文版）一键同步官方上游脚本
#
# 预演（默认，不改工作区）：
#   pwsh scripts/cn-sync-upstream.ps1
#   pwsh scripts/cn-sync-upstream.ps1 -DryRun
#
# 实际合并（快进 main/master，再在 cn-main 合入 upstream/main，并运行词典自检）：
#   pwsh scripts/cn-sync-upstream.ps1 -Apply
# ============================================================================
param(
    [switch]$DryRun,
    [switch]$Apply,
    [string]$JcodeRepo
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

if ($DryRun -and $Apply) { throw '不能同时指定 -DryRun 与 -Apply。' }
$execute = [bool]$Apply

$Root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $JcodeRepo) { $JcodeRepo = '../jcode' }
if (-not [System.IO.Path]::IsPathRooted($JcodeRepo)) {
    $JcodeRepo = Join-Path $Root $JcodeRepo
}
$JcodeRepo = [System.IO.Path]::GetFullPath($JcodeRepo)

$UiPaths = @(
    'crates/jcode-desktop-ui',
    'crates/jcode-desktop-accounts-ui',
    'crates/jcode-desktop-voice',
    'crates/jcode-desktop-i18n',
    'crates/jcode-desktop-ui-core',
    'src'
)

function Invoke-Git {
    param([string]$RepoPath, [string[]]$Arguments)
    $lines = @(& git -C $RepoPath @Arguments)
    $code = $LASTEXITCODE
    return [pscustomobject]@{
        Code  = $code
        Lines = $lines
        Text  = ($lines -join "`n").Trim()
    }
}

function Assert-GitRepo {
    param([string]$RepoPath, [string]$Label)
    if (-not (Test-Path -LiteralPath $RepoPath)) {
        throw "$Label 目录不存在：$RepoPath"
    }
    $check = Invoke-Git $RepoPath @('rev-parse', '--is-inside-work-tree')
    if ($check.Code -ne 0 -or $check.Text -ne 'true') {
        throw "$Label 不是有效的 Git 工作区：$RepoPath"
    }
    $remote = Invoke-Git $RepoPath @('remote', 'get-url', 'upstream')
    if ($remote.Code -ne 0) {
        throw "$Label 缺少 upstream 远程仓库。请先执行：git -C `"$RepoPath`" remote add upstream <官方仓库 URL>"
    }
}

function Assert-Clean {
    param([string]$RepoPath, [string]$Label)
    $status = Invoke-Git $RepoPath @('status', '--porcelain')
    if ($status.Code -ne 0) { throw "无法读取 $Label 工作区状态：$RepoPath" }
    if ($status.Lines.Count -gt 0) {
        Write-Host "$Label 工作区存在未提交改动：" -ForegroundColor Yellow
        $status.Lines | ForEach-Object { Write-Host "  $_" }
        throw "$Label 工作区不干净。请先提交或暂存改动后再同步上游。"
    }
}

function Show-Lines {
    param($Lines, [string]$Prefix = '  ')
    foreach ($line in @($Lines)) {
        if ($null -ne $line -and "$line".Trim().Length -gt 0) {
            Write-Host "$Prefix$line"
        }
    }
}

function Get-LatestTag {
    param([string]$RepoPath, [string]$Pattern)
    $result = Invoke-Git $RepoPath @('tag', '--list', $Pattern, '--sort=-v:refname')
    if ($result.Code -ne 0 -or $result.Lines.Count -eq 0) { return '(无)' }
    return @($result.Lines)[0]
}

function Assert-RefExists {
    param(
        [string]$RepoPath,
        [string]$Label,
        [string]$Ref
    )
    $check = Invoke-Git $RepoPath @('rev-parse', '--verify', '--quiet', $Ref)
    if ($check.Code -ne 0 -or [string]::IsNullOrWhiteSpace($check.Text)) {
        throw "[$Label] 上游目标分支 ref 不存在：$Ref。请先执行 git -C `"$RepoPath`" fetch upstream 并确认远程分支名（桌面端为 upstream/main，jcode 为 upstream/master）。"
    }
    Write-Host "[$Label] 上游目标分支 ref 已确认：$Ref ($($check.Text.Substring(0, [Math]::Min(9, $check.Text.Length))))"
}

# 中文定制核心高风险文件：上游一旦改动这些路径，合并后必须人工复核。
$HighRiskPatterns = @(
    'jcode-telemetry-core',
    'pricing\.rs',
    'dict_[^/]*\.rs',
    'package-windows-cn\.ps1'
)

function Show-HighRiskChanges {
    param(
        [string]$RepoPath,
        [string]$Label
    )
    # HEAD^1 为合并前的 cn-main，HEAD 为刚完成的合并提交，两者之差即本次合入的上游变更。
    $diff = Invoke-Git $RepoPath @('diff', '--name-only', 'HEAD^1', 'HEAD')
    if ($diff.Code -ne 0) {
        Write-Host "[$Label] 无法计算本次合入的高风险文件清单（HEAD^1 不可用），请手动执行 git -C `"$RepoPath`" diff --name-only HEAD^1 HEAD 复核。"
        return
    }
    $changed = @($diff.Lines | Where-Object { $_ -and $_.Trim().Length -gt 0 })
    $hits = @($changed | Where-Object {
        $path = $_
        $HighRiskPatterns | Where-Object { $path -match $_ }
    })
    Write-Host "[$Label] 本次合入变更文件共 $($changed.Count) 个，其中中文定制核心高风险文件 $($hits.Count) 个："
    if ($hits.Count -eq 0) {
        Write-Host '  （未发现高风险文件变更）'
    } else {
        $hits | ForEach-Object { Write-Host "  高风险：$_" -ForegroundColor Yellow }
        Write-Host '  请人工复核以上文件：遥测核心隔离、计价表、中文词典与中文打包脚本最容易被上游覆盖。'
    }
}

function Show-RecommendedVerification {
    Write-Host ''
    Write-Host '推荐验证命令：'
    Write-Host '  python scripts/cn-check-i18n.py'
    Write-Host '  cargo test --config "build.rustc-wrapper=''" -p jcode-desktop-model -p jcode-desktop-updater'
    Write-Host '  pwsh scripts/screenshot.py target/ui-review.png   # 如本次合入涉及 UI，请目视复核截图'
}

function Update-LocalBranchFastForward {
    param(
        [string]$RepoPath,
        [string]$Label,
        [string]$BranchName,
        [string]$UpstreamRef
    )
    $ancestor = Invoke-Git $RepoPath @('merge-base', '--is-ancestor', $BranchName, $UpstreamRef)
    if ($ancestor.Code -ne 0) {
        Write-Host "[$Label] 警告：本地 $BranchName 不是 $UpstreamRef 的祖先（可能已分叉），跳过快进更新。" -ForegroundColor Yellow
        return
    }
    $currentBranch = (Invoke-Git $RepoPath @('rev-parse', '--abbrev-ref', 'HEAD')).Text
    if ($currentBranch -eq $BranchName) {
        $merge = Invoke-Git $RepoPath @('merge', '--ff-only', $UpstreamRef)
        if ($merge.Code -ne 0) { throw "[$Label] $BranchName 快进到 $UpstreamRef 失败。" }
    } else {
        $force = Invoke-Git $RepoPath @('branch', '-f', $BranchName, $UpstreamRef)
        if ($force.Code -ne 0) { throw "[$Label] 无法快进更新本地 $BranchName 到 $UpstreamRef。" }
    }
    Write-Host "[$Label] 本地 $BranchName 已快进到 $UpstreamRef。" -ForegroundColor Green
}

# ---- 1. 检查两个仓库 -------------------------------------------------------
Write-Host '===== 1/4 检查工作区状态 ====='
Assert-GitRepo $Root 'jcode-desktop'
Assert-GitRepo $JcodeRepo 'jcode'
Assert-Clean $Root 'jcode-desktop'
Assert-Clean $JcodeRepo 'jcode'

# ---- 2. 拉取官方上游 ------------------------------------------------------
Write-Host ''
Write-Host '===== 2/4 拉取官方上游（git fetch upstream --tags） ====='
foreach ($entry in @(@{ Path = $Root; Label = 'jcode-desktop' }, @{ Path = $JcodeRepo; Label = 'jcode' })) {
    Write-Host "拉取 $($entry.Label) ..."
    $fetch = Invoke-Git $entry.Path @('fetch', 'upstream', '--tags')
    if ($fetch.Code -ne 0) {
        throw "拉取 $($entry.Label) 的 upstream 失败（退出码 $($fetch.Code)）。请检查网络连接与 upstream 远程配置。"
    }
}

# 合入前校验上游目标分支 ref 存在，避免在错误 ref 上合并。
Assert-RefExists $Root 'jcode-desktop' 'upstream/main'
Assert-RefExists $JcodeRepo 'jcode' 'upstream/master'

# ---- 3. 展示上游变更概览 ---------------------------------------------------
Write-Host ''
Write-Host '===== 3/4 上游变更概览 ====='
$desktopBranch = (Invoke-Git $Root @('rev-parse', '--abbrev-ref', 'HEAD')).Text
$desktopCount = Invoke-Git $Root @('rev-list', '--count', 'HEAD..upstream/main')
$desktopLatestTag = Get-LatestTag $Root 'desktop-v*'
$localDesktopVersion = '(未知)'
$cargoPath = Join-Path $Root 'Cargo.toml'
if (Test-Path -LiteralPath $cargoPath) {
    $cargoText = Get-Content -LiteralPath $cargoPath -Raw -Encoding UTF8
    $versionMatch = [regex]::Match($cargoText, '(?m)^\s*version\s*=\s*"([^"]+)"')
    if ($versionMatch.Success) { $localDesktopVersion = $versionMatch.Groups[1].Value }
}
Write-Host "[jcode-desktop] 当前分支：$desktopBranch，Cargo.toml 版本：$localDesktopVersion，上游最新 tag：$desktopLatestTag"
Write-Host "[jcode-desktop] 上游新增 commit 数：$($desktopCount.Text)"
$uiLog = Invoke-Git $Root (@('log', '--oneline', '--no-decorate', 'HEAD..upstream/main', '--') + $UiPaths)
if ($uiLog.Lines.Count -gt 0) {
    Write-Host '[jcode-desktop] 涉及 UI / i18n 文件的上游变更：'
    Show-Lines $uiLog.Lines
    $uiStat = Invoke-Git $Root (@('diff', '--stat', 'HEAD...upstream/main', '--') + $UiPaths)
    if ($uiStat.Lines.Count -gt 0) {
        Write-Host '[jcode-desktop] UI / i18n 文件改动统计：'
        Show-Lines $uiStat.Lines
    }
} else {
    Write-Host '[jcode-desktop] 上游没有涉及 UI / i18n 文件的新变更。'
}

$jcodeBranch = (Invoke-Git $JcodeRepo @('rev-parse', '--abbrev-ref', 'HEAD')).Text
$jcodeCount = Invoke-Git $JcodeRepo @('rev-list', '--count', 'HEAD..upstream/master')
$jcodeLatestTag = Get-LatestTag $JcodeRepo 'v*'
Write-Host "[jcode] 当前分支：$jcodeBranch，上游最新 tag：$jcodeLatestTag"
Write-Host "[jcode] 上游新增 commit 数：$($jcodeCount.Text)"
$jcodeStat = Invoke-Git $JcodeRepo @('diff', '--stat', 'HEAD...upstream/master')
if ($jcodeStat.Lines.Count -gt 0) {
    Show-Lines ($jcodeStat.Lines | Select-Object -Last 6)
}

if (-not $execute) {
    Write-Host ''
    Write-Host '===== 预演模式结束（未改动工作区） =====' -ForegroundColor Cyan
    Write-Host '确认无误后执行合并：'
    Write-Host '  pwsh scripts/cn-sync-upstream.ps1 -Apply'
    exit 0
}

# ---- 4. 执行合并 -----------------------------------------------------------
Write-Host ''
Write-Host '===== 4/4 执行合并 ====='
Update-LocalBranchFastForward $JcodeRepo 'jcode' 'master' 'upstream/master'
$jcodeCnExists = Invoke-Git $JcodeRepo @('rev-parse', '--verify', '--quiet', 'refs/heads/cn-main')
if ($jcodeCnExists.Code -eq 0) {
    $jcodeBranchNow = (Invoke-Git $JcodeRepo @('rev-parse', '--abbrev-ref', 'HEAD')).Text
    if ($jcodeBranchNow -ne 'cn-main') {
        Write-Host "[jcode] 当前分支为 $jcodeBranchNow，切换到 cn-main ..."
        $jcodeSwitch = Invoke-Git $JcodeRepo @('switch', 'cn-main')
        if ($jcodeSwitch.Code -ne 0) { throw '[jcode] 切换到 cn-main 失败。' }
    }
    Write-Host '[jcode] 在 cn-main 执行：git merge --no-edit upstream/master'
    $jcodeMerge = Invoke-Git $JcodeRepo @('merge', '--no-edit', 'upstream/master')
    if ($jcodeMerge.Code -ne 0) {
        $jcodeConflicts = Invoke-Git $JcodeRepo @('diff', '--name-only', '--diff-filter=U')
        Write-Host ''
        Write-Host '!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!' -ForegroundColor Red
        Write-Host '[jcode] 合并发生冲突，需要手动解决（通常仅涉 jcode-telemetry-core）：' -ForegroundColor Red
        if ($jcodeConflicts.Lines.Count -gt 0) {
            Show-Lines $jcodeConflicts.Lines
        }
        Write-Host '解决后执行：git -C ../jcode add <文件> && git -C ../jcode commit --no-edit'
        Write-Host '放弃合并：git -C ../jcode merge --abort'
        Write-Host '!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!' -ForegroundColor Red
        exit 1
    }
    Show-Lines ($jcodeMerge.Lines | Select-Object -First 8)
    Write-Host '[jcode] cn-main 合并完成。' -ForegroundColor Green
} elseif ($jcodeBranch -ne 'master') {
    Write-Host "[jcode] 当前检出分支为 $jcodeBranch，仅更新本地 master，不切换分支。" -ForegroundColor Yellow
}
Update-LocalBranchFastForward $Root 'jcode-desktop' 'main' 'upstream/main'

# 切换到 cn-main 合并上游
$branchNow = (Invoke-Git $Root @('rev-parse', '--abbrev-ref', 'HEAD')).Text
if ($branchNow -ne 'cn-main') {
    $exists = Invoke-Git $Root @('rev-parse', '--verify', '--quiet', 'refs/heads/cn-main')
    if ($exists.Code -ne 0) {
        throw '未找到本地 cn-main 分支。请先创建：git -C jcode-desktop switch -c cn-main main'
    }
    Write-Host "[jcode-desktop] 当前分支为 $branchNow，切换到 cn-main ..."
    $switch = Invoke-Git $Root @('switch', 'cn-main')
    if ($switch.Code -ne 0) { throw '切换到 cn-main 失败。' }
}

Write-Host '[jcode-desktop] 在 cn-main 执行：git merge --no-edit upstream/main'
$merge = Invoke-Git $Root @('merge', '--no-edit', 'upstream/main')
if ($merge.Code -ne 0) {
    $conflicts = Invoke-Git $Root @('diff', '--name-only', '--diff-filter=U')
    Write-Host ''
    Write-Host '!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!' -ForegroundColor Red
    Write-Host '合并发生冲突，需要手动解决：' -ForegroundColor Red
    if ($conflicts.Lines.Count -gt 0) {
        Write-Host '冲突文件清单：' -ForegroundColor Yellow
        Show-Lines $conflicts.Lines
    } else {
        Write-Host '未能自动识别冲突文件，请查看上方 git 输出。' -ForegroundColor Yellow
    }
    Write-Host ''
    Write-Host '排查指引：'
    Write-Host '  1. 打开上述冲突文件，搜索 <<<<<<< / ======= / >>>>>>> 标记。'
    Write-Host '  2. 词典文件（dict_*.rs）冲突：保留全部中文译文后执行 python scripts/cn-check-i18n.py --fix-sort。'
    Write-Host '  3. UI 冲突：保留中文 tr("...") 调用，把上游新增英文文案补进词典。'
    Write-Host '  4. 解决后执行：git add <文件> && git commit --no-edit（或 git merge --continue）。'
    Write-Host '  5. 放弃本次合并：git merge --abort。'
    Write-Host '!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!' -ForegroundColor Red
    exit 1
}

Show-Lines ($merge.Lines | Select-Object -First 12)
Write-Host '[jcode-desktop] 合并完成。' -ForegroundColor Green

# 合入后自动检查 i18n 词典完整性与新增英文文案
Write-Host ''
Write-Host '===== 自动检查 i18n 词典 ====='
& python (Join-Path $Root 'scripts/cn-check-i18n.py')
$checkCode = $LASTEXITCODE
if ($checkCode -ne 0) {
    Write-Host ''
    Write-Host 'i18n 检查发现问题：请补全缺失词条并运行 python scripts/cn-check-i18n.py --fix-sort，直到检查通过。' -ForegroundColor Yellow
    exit $checkCode
}
Write-Host ''
Write-Host '上游同步完成，i18n 检查通过。' -ForegroundColor Green

# 合入完成后打印中文定制核心高风险文件变更清单与推荐验证命令。
Write-Host ''
Write-Host '===== 合入后高风险文件清单 ====='
Show-HighRiskChanges $Root 'jcode-desktop'
Show-HighRiskChanges $JcodeRepo 'jcode'
Show-RecommendedVerification
