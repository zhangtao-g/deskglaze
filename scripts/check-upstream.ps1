param(
    [switch]$TestToast,
    [switch]$ForceNotify
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

$RepoDir   = 'D:\projectZT\deskglaze'
$StateDir  = Join-Path $env:APPDATA 'DeskGlaze'
$StateFile = Join-Path $StateDir 'upstream-watch.json'
$LogFile   = Join-Path $StateDir 'upstream-updates.log'

if (-not (Test-Path $StateDir)) { New-Item -ItemType Directory -Path $StateDir -Force | Out-Null }

function Show-DesktopNotification {
    param(
        [string]$Title,
        [string]$Message
    )
    # 优先使用 Windows 原生 Toast 通知，失败时回退到系统托盘气泡
    try {
        [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
        [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null
        $escTitle = [System.Security.SecurityElement]::Escape($Title)
        $escMsg   = [System.Security.SecurityElement]::Escape($Message)
        $xmlStr = @"
<toast duration="long">
  <visual>
    <binding template="ToastGeneric">
      <text>$escTitle</text>
      <text>$escMsg</text>
    </binding>
  </visual>
</toast>
"@
        $xml = New-Object Windows.Data.Xml.Dom.XmlDocument
        $xml.LoadXml($xmlStr)
        $toast = [Windows.UI.Notifications.ToastNotification]::new($xml)
        $appId = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
        [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($appId).Show($toast)
        return
    } catch {
        # Fallback to WinForms NotifyIcon balloon
        Add-Type -AssemblyName System.Windows.Forms
        Add-Type -AssemblyName System.Drawing
        $ni = New-Object System.Windows.Forms.NotifyIcon
        $ni.Icon = [System.Drawing.SystemIcons]::Information
        $ni.Visible = $true
        $ni.ShowBalloonTip(10000, $Title, $Message, [System.Windows.Forms.ToolTipIcon]::Info)
        Start-Sleep -Seconds 6
        $ni.Dispose()
    }
}

if ($TestToast) {
    Show-DesktopNotification -Title 'DeskGlaze 上游监控已就绪' -Message '已开启 perfree/deskglaze 更新检测，有新优化时将自动从桌面提醒你。'
    Write-Host 'Test notification sent.'
    exit 0
}

if (-not (Test-Path (Join-Path $RepoDir '.git'))) {
    throw "Repo not found: $RepoDir"
}

Push-Location $RepoDir
try {
    # 确保 upstream 指向原作者仓库
    $remotes = git remote
    if ($remotes -notcontains 'upstream') {
        git remote add upstream https://github.com/perfree/deskglaze.git
    }

    git fetch upstream --tags --quiet

    $upstreamSha = (git rev-parse upstream/main).Trim()
    $latestTag   = (git describe --tags --abbrev=0 upstream/main 2>$null)
    if ($latestTag) { $latestTag = $latestTag.Trim() } else { $latestTag = 'unknown' }

    # 读取上次记录的基准
    $state = $null
    if (Test-Path $StateFile) {
        $state = Get-Content $StateFile -Raw -Encoding UTF8 | ConvertFrom-Json
    } else {
        # 首次初始化：以当前已合并的 merge-base 作为基准
        $baseSha = (git merge-base HEAD upstream/main).Trim()
        $state = [PSCustomObject]@{
            merged_upstream_sha = $baseSha
            last_notified_sha   = $baseSha
            last_checked        = (Get-Date -Format 'yyyy-MM-dd HH:mm:ss')
        }
        $state | ConvertTo-Json | Set-Content -Path $StateFile -Encoding UTF8
    }

    $base = $state.merged_upstream_sha
    $aheadCount = [int]((git rev-list --count "$base..$upstreamSha").Trim())

    if ($aheadCount -gt 0 -and ($ForceNotify -or $state.last_notified_sha -ne $upstreamSha)) {
        $subjects = @(git log --pretty=format:'- %h %s' -n 3 "$base..$upstreamSha")
        $summary = ($subjects -join "`n")
        $msg = "上游 perfree/deskglaze ($latestTag) 新增 $aheadCount 个提交：`n$summary`n请在终端让我同步上游优化并合并到 GPU 渲染分支。"

        Show-DesktopNotification -Title "DeskGlaze 上游有新更新 ($latestTag)" -Message $msg

        $logEntry = "[$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')] UPSTREAM UPDATE: $base -> $upstreamSha ($aheadCount commits, tag=$latestTag)`n$summary`n"
        Add-Content -Path $LogFile -Value $logEntry -Encoding UTF8

        $state.last_notified_sha = $upstreamSha
    }

    $state.last_checked = (Get-Date -Format 'yyyy-MM-dd HH:mm:ss')
    $state | ConvertTo-Json | Set-Content -Path $StateFile -Encoding UTF8
    Write-Host "Checked upstream: base=$base latest=$upstreamSha ahead=$aheadCount tag=$latestTag"
} finally {
    Pop-Location
}
