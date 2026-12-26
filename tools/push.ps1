# 推送到 GitHub，或發佈新版。按兩下 push.cmd 會出現選單，也可以直接：
#   push.cmd "改了什麼"          提交並推送
#   push.cmd release 1.2.5      發佈新版
param([string]$What, [string]$Version)

$utf8 = New-Object System.Text.UTF8Encoding $false
[Console]::OutputEncoding = $utf8
Set-Location -LiteralPath (Split-Path $PSScriptRoot)

function Stop-Here($text) { Write-Host "`n$text" -ForegroundColor Red; exit 1 }
function Invoke-Git {
    & git -c core.quotepath=false -c core.safecrlf=false @args
    if ($LASTEXITCODE) { Stop-Here "git $($args[0]) 沒有成功，後面的步驟都沒有做。原因見上面的訊息。" }
}
function Read-Text($file) { [IO.File]::ReadAllText((Join-Path $PWD $file), $utf8) }
function Write-Text($file, $text) { [IO.File]::WriteAllText((Join-Path $PWD $file), $text, $utf8) }
function Read-Line($question) { "$(Read-Host $question)".Trim() }
function Confirm-Step($question) { (Read-Line "$question (y/n)") -match '^[yY]' }

# 列出會提交的檔案；沒有改動時回傳 $false
function Show-Changes {
    $list = @(Invoke-Git status --short)
    if (-not $list) { return $false }
    Write-Host "`n會提交這些檔案：" -ForegroundColor Cyan
    $list | ForEach-Object { Write-Host "  $_" }
    $true
}

function Submit-Changes($message) {
    Invoke-Git add -A
    & git diff --cached --quiet
    if ($LASTEXITCODE) {
        # 用檔案傳，訊息裡有引號也不會壞掉
        $file = [IO.Path]::GetTempFileName()
        [IO.File]::WriteAllText($file, $message, $utf8)
        & git commit -q -F $file
        $failed = $LASTEXITCODE
        Remove-Item -LiteralPath $file
        if ($failed) { Stop-Here '提交沒有成功，什麼都沒有推送。原因見上面的訊息。' }
    }
    Invoke-Git push origin HEAD
}

function Push-Work($message) {
    $changed = Show-Changes
    $ahead = [int](Invoke-Git rev-list --count "origin/$branch..HEAD")
    if (-not $changed -and -not $ahead) { Write-Host "`n沒有要推送的東西。"; return }
    if ($changed -and -not $message) {
        $message = (Read-Line "`n改了什麼（直接按 Enter 取消）")
        if (-not $message) { Write-Host '已取消。'; return }
    }
    Submit-Changes $message
    Write-Host "`n推送完成。測試和編譯的結果：$site/actions" -ForegroundColor Green
}

function Publish-Version($version) {
    if ($branch -ne 'main') { Stop-Here "目前在 $branch 分支，要在 main 才能發佈。" }
    $cargo = Read-Text 'Cargo.toml'
    $now = [regex]::Match($cargo, '(?m)^version = "([^"]+)"').Groups[1].Value
    if (-not $version) { $version = (Read-Line "`n目前是 $now，新版本是（直接按 Enter 取消）") }
    if (-not $version) { Write-Host '已取消。'; return }
    if ($version -notmatch '^\d+\.\d+\.\d+$') { Stop-Here "版本要寫成像 1.2.5 這樣，不是「$version」。" }
    if ([version]$version -lt [version]$now) { Stop-Here "新版本 $version 比目前的 $now 還舊。" }
    $tag = "releases-$version"
    if (Invoke-Git ls-remote --tags origin "refs/tags/$tag") { Stop-Here "GitHub 上已經有 $tag（發佈過，或上次沒有通過測試），請換一個版本。" }

    # 更新紀錄：已經寫好就用寫好的，沒有就現在問
    $log = Read-Text 'CHANGELOG.md'
    $section = [regex]::Match($log, "(?ms)^## $([regex]::Escape($version))\r?\n(.*?)(?=^## |\z)")
    if ($section.Success) {
        $notes = $section.Groups[1].Value.Trim()
        if (-not $notes) { Stop-Here "CHANGELOG.md 的「## $version」下面還沒有寫內容。" }
    } else {
        Write-Host "`n這一版改了什麼？一行寫一項，寫完按一次空白的 Enter。" -ForegroundColor Cyan
        $lines = @()
        while ($line = (Read-Line '-')) { $lines += "- $line" }
        if (-not $lines) { Write-Host '沒有寫內容，已取消。'; return }
        $notes = $lines -join "`n"
    }

    Write-Host "`n$version 的更新內容：" -ForegroundColor Cyan
    Write-Host $notes
    [void](Show-Changes)
    Write-Host "`n測試和編譯通過後會自動發佈，已經安裝的人會收到更新。" -ForegroundColor Yellow
    if (-not (Confirm-Step "發佈 $version 嗎？")) { Write-Host '已取消，檔案都沒有改。'; return }

    if (-not $section.Success) {
        $nl = if ($log.Contains("`r`n")) { "`r`n" } else { "`n" }
        $new = "## $version`n`n$notes`n`n".Replace("`n", $nl)
        $at = [regex]::Match($log, '(?m)^## ')
        $log = if ($at.Success) { $log.Insert($at.Index, $new) } else { $log.TrimEnd() + $nl + $nl + $new }
        Write-Text 'CHANGELOG.md' $log
    }
    if ($version -ne $now) {
        Write-Text 'Cargo.toml' ([regex]'(?m)^version = "[^"]+"').Replace($cargo, "version = `"$version`"", 1)
        $own = [regex]'(name = "explorer"\r?\nversion = ")[^"]+'
        Write-Text 'Cargo.lock' $own.Replace((Read-Text 'Cargo.lock'), "`${1}$version", 1)
    }
    Submit-Changes $version
    # 上次推到一半失敗時，標籤可能已經在了
    Invoke-Git tag -f $tag
    Invoke-Git push origin "refs/tags/$tag"
    Write-Host "`n已送出。測試和編譯都通過後就會自動發佈，進度：$site/actions" -ForegroundColor Green
    Write-Host '如果測試或編譯失敗，就不會發佈。'
}

$branch = Invoke-Git branch --show-current
if (-not $branch) { Stop-Here '目前不在任何分支上，請先切換到 main。' }
$site = (Invoke-Git remote get-url origin) -replace '\.git$'
Invoke-Git fetch -q origin
& git rev-parse -q --verify "refs/remotes/origin/$branch" | Out-Null
if ($LASTEXITCODE) { Stop-Here "GitHub 上還沒有 $branch 分支，第一次請自己執行 git push -u origin $branch" }
if ([int](Invoke-Git rev-list --count "HEAD..origin/$branch")) {
    Stop-Here 'GitHub 上有你電腦還沒有的提交。請先執行 git pull，再推一次。'
}

if ($What -eq 'release') { Publish-Version $Version }
elseif ($What) { Push-Work $What }
else {
    Write-Host '1. 推送改動'
    Write-Host '2. 發佈新版'
    switch ((Read-Line '選哪一個（直接按 Enter 取消）')) {
        '1' { Push-Work }
        '2' { Publish-Version }
        default { Write-Host '已取消。' }
    }
}
