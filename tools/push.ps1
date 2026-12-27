# 推送到 GitHub，或發佈新版。按兩下 push.cmd 會出現選單，也可以直接：
#   push.cmd "改了什麼"          提交並推送
#   push.cmd "1.2.6：改了什麼"   提交、推送並發佈新版
#   push.cmd release 1.2.6      發佈新版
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

# 提交全部改動再推送。有 $tag 時分支和標籤一起送出，要嘛都成功，要嘛都沒有
function Submit-Changes($message, $tag) {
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
    if ($tag) {
        # 上次推送失敗時，標籤可能已經在了
        Invoke-Git tag -f $tag
        Invoke-Git push --atomic origin HEAD "refs/tags/$tag"
    } else { Invoke-Git push origin HEAD }
}

function Get-Version { [regex]::Match((Read-Text 'Cargo.toml'), '(?m)^version = "([^"]+)"').Groups[1].Value }

# 更新紀錄裡這一版的內容；沒有這一段時回傳 $null
function Get-Notes($version) {
    $m = [regex]::Match((Read-Text 'CHANGELOG.md'), "(?ms)^## $([regex]::Escape($version))\r?\n(.*?)(?=^## |\z)")
    if ($m.Success) { $m.Groups[1].Value.Trim() }
}

function Test-Released($version) { [bool](Invoke-Git ls-remote --tags origin "refs/tags/releases-$version") }

# 這一版發佈之後的提交。以 GitHub 上的標籤為準，電腦裡不一定有同一個
function Get-Unreleased($version) {
    $at = "$(Invoke-Git ls-remote --tags origin "refs/tags/releases-$version")" -replace '\s.*'
    & git merge-base --is-ancestor $at HEAD 2>$null
    if (-not $LASTEXITCODE) { Invoke-Git log --format=%s "$at..HEAD" }
}

# 說明開頭的版本，例如「1.2.6：修正拖曳」。沒有寫、比目前舊或已經發佈過的，就只是普通的說明
function Get-MessageVersion($message) {
    $m = [regex]::Match("$message", '^\s*(?:releases-|v)?(\d+\.\d+\.\d+)(?![0-9A-Za-z.-])')
    if (-not $m.Success) { return }
    $version = $m.Groups[1].Value
    if ([version]$version -ge [version](Get-Version) -and -not (Test-Released $version)) { $version }
}

# 檔案裡已經寫好、但還沒發佈的版本
function Get-PendingVersion {
    $now = Get-Version
    $top = [regex]::Match((Read-Text 'CHANGELOG.md'), '(?m)^## (\d+\.\d+\.\d+)\r?$').Groups[1].Value
    $version = if ($top -and [version]$top -gt [version]$now) { $top } else { $now }
    if (-not (Test-Released $version)) { $version }
}

function Push-Work($message) {
    $asked = [bool]$message
    $changed = Show-Changes
    $ahead = [int](Invoke-Git rev-list --count "origin/$branch..HEAD")
    if ($changed -and -not $message) {
        $message = (Read-Line "`n改了什麼（直接按 Enter 取消）")
        if (-not $message) { Write-Host '已取消。'; return }
    }

    # 只有 main 能發佈
    if ($branch -eq 'main') {
        $version = Get-MessageVersion $message
        if (-not $version) { $version = Get-PendingVersion }
        if (-not $version) {
            $now = Get-Version
            $since = @(Get-Unreleased $now)
            if (-not $changed -and -not $since) { Write-Host "`n沒有要推送的東西。"; return }
            $v = [version]$now
            $next = "$($v.Major).$($v.Minor).$($v.Build + 1)"
            if ($asked) {
                Write-Host "`n這次只推送，不發佈。要一起發佈的話，說明開頭寫上版本，例如「$next：改了什麼」。" -ForegroundColor Yellow
            } else {
                if (-not $changed) {
                    Write-Host "`n$now 之後的這些提交還沒有發佈：" -ForegroundColor Cyan
                    $since | ForEach-Object { Write-Host "  $_" }
                }
                $answer = (Read-Line "`n要一起發佈成哪一版（直接按 Enter 是 $next，也可以輸入別的版本，n 是只推送）")
                if (-not $answer) { $version = $next } elseif ($answer -notmatch '^[nN]') { $version = $answer }
            }
        }
        if ($version) {
            if (Publish-Version $version $message) { return }
            if (-not $changed -and -not $ahead) { return }
            if (-not (Confirm-Step "`n那只推送、不發佈嗎？")) { Write-Host '已取消，什麼都沒有推送。'; return }
        }
    }

    if (-not $changed -and -not $ahead) { Write-Host "`n沒有要推送的東西。"; return }
    Submit-Changes $message
    Write-Host "`n推送完成，沒有發佈新版。有改到程式的話，測試和編譯的結果在：$site/actions" -ForegroundColor Green
}

# 改好版本和更新紀錄，連同所有改動一起推送並發佈。有發佈時回傳 $true，取消時回傳 $false
function Publish-Version($version, $message) {
    if ($branch -ne 'main') { Stop-Here "目前在 $branch 分支，要在 main 才能發佈。" }
    $now = Get-Version
    if (-not $version) { $version = (Read-Line "`n目前是 $now，新版本是（直接按 Enter 取消）") }
    if (-not $version) { Write-Host '已取消。'; return $false }
    if ($version -notmatch '^\d+\.\d+\.\d+$') { Stop-Here "版本要寫成像 1.2.5 這樣，不是「$version」。" }
    if ([version]$version -lt [version]$now) { Stop-Here "新版本 $version 比目前的 $now 還舊。" }
    $tag = "releases-$version"
    if (Test-Released $version) { Stop-Here "GitHub 上已經有 $tag（發佈過，或上次沒有通過測試），請換一個版本。" }

    # 更新紀錄：已經寫好就用寫好的，再來是剛才輸入的說明，都沒有才問
    $notes = Get-Notes $version
    $written = $null -ne $notes
    if ($written -and -not $notes) { Stop-Here "CHANGELOG.md 的「## $version」下面還沒有寫內容。" }
    if (-not $written) {
        $text = ("$message" -replace "^\s*(?:releases-|v)?$([regex]::Escape($version))\s*[:：,，、]?\s*").Trim()
        if ($text) { $notes = "- $text" }
        else {
            Write-Host "`n這一版改了什麼？一行寫一項，寫完按一次空白的 Enter。" -ForegroundColor Cyan
            $lines = @()
            while ($line = (Read-Line '-')) { $lines += "- $line" }
            if (-not $lines) { Write-Host '沒有寫內容，已取消。'; return $false }
            $notes = $lines -join "`n"
        }
    }

    Write-Host "`n$version 的更新內容：" -ForegroundColor Cyan
    Write-Host $notes
    [void](Show-Changes)
    Write-Host "`n測試和編譯通過後會自動發佈，已經安裝的人會收到更新。" -ForegroundColor Yellow
    if (-not (Confirm-Step "推送並發佈 $version 嗎？")) { Write-Host '沒有發佈，檔案都沒有改。'; return $false }

    if (-not $written) {
        $log = Read-Text 'CHANGELOG.md'
        $nl = if ($log.Contains("`r`n")) { "`r`n" } else { "`n" }
        $new = "## $version`n`n$notes`n`n".Replace("`n", $nl)
        $at = [regex]::Match($log, '(?m)^## ')
        $log = if ($at.Success) { $log.Insert($at.Index, $new) } else { $log.TrimEnd() + $nl + $nl + $new }
        Write-Text 'CHANGELOG.md' $log
    }
    if ($version -ne $now) {
        Write-Text 'Cargo.toml' ([regex]'(?m)^version = "[^"]+"').Replace((Read-Text 'Cargo.toml'), "version = `"$version`"", 1)
        $own = [regex]'(name = "explorer"\r?\nversion = ")[^"]+'
        Write-Text 'Cargo.lock' $own.Replace((Read-Text 'Cargo.lock'), "`${1}$version", 1)
    }
    if (-not $message) { $message = $version }
    elseif ($message -notmatch "^\s*(?:releases-|v)?$([regex]::Escape($version))(?![0-9])") { $message = "$version：$message" }
    # git 的輸出不能混進回傳值
    Submit-Changes $message $tag | Out-Host
    Write-Host "`n改動和 $version 都推送了。測試和編譯都通過後就會自動發佈，進度：$site/actions" -ForegroundColor Green
    Write-Host '如果測試或編譯失敗，就不會發佈。'
    return $true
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

if ($What -eq 'release') { [void](Publish-Version $Version) }
elseif ($What) { Push-Work $What }
else {
    Write-Host '1. 推送改動（會問要不要一起發佈新版）'
    Write-Host '2. 直接發佈新版'
    switch ((Read-Line '選哪一個（直接按 Enter 取消）')) {
        '1' { Push-Work }
        '2' { [void](Publish-Version) }
        default { Write-Host '已取消。' }
    }
}
