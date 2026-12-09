& {
    $ErrorActionPreference = 'Stop'
    $base = 'https://github.com/TavernMaster/x11-light-battery/releases/latest/download'
    $installDir = Join-Path $env:LOCALAPPDATA 'Programs\Mouse Battery'
    $installed = Join-Path $installDir 'x11-indicator.exe'
    $startup = Join-Path ([Environment]::GetFolderPath('Startup')) 'Mouse Battery.lnk'

    if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -and $env:PROCESSOR_ARCHITEW6432 -ne 'AMD64') {
        throw 'Для этого релиза требуется Windows x64.'
    }

    function Invoke-Indicator([string] $exe, [string] $command, [string] $directory) {
        $stdout = Join-Path $directory 'stdout.txt'
        $stderr = Join-Path $directory 'stderr.txt'
        $process = Start-Process -FilePath $exe -ArgumentList $command -WindowStyle Hidden -Wait -PassThru `
            -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        $output = Get-Content -LiteralPath $stdout,$stderr -Encoding UTF8
        if ($process.ExitCode -ne 0) {
            $message = "Mouse Battery завершилась с кодом $($process.ExitCode)."
            if ($output) { $message += "`n" + ($output -join "`n") }
            throw $message
        }
        $output
    }

    function Select-InstallerAction([string] $operation, [string] $status, [bool] $failed) {
        if ([Console]::IsInputRedirected -or [Console]::IsOutputRedirected) {
            throw 'Откройте установщик в интерактивном терминале.'
        }

        $choices = @('Проверка мыши', $operation, 'Выход')
        $actions = @('test', 'manage', 'exit')
        $selected = 0
        [Console]::Clear()
        [Console]::WriteLine('Mouse Battery · ↑/↓ и Enter')
        if ($status) {
            if ($failed) { Write-Host $status -ForegroundColor Red } else { [Console]::WriteLine($status) }
            [Console]::WriteLine()
        }
        [Console]::WriteLine("> $($choices[0])")
        [Console]::WriteLine("  $($choices[1])")
        [Console]::WriteLine("  $($choices[2])")
        $bottom = [Console]::CursorTop
        $top = $bottom - $choices.Count

        while ($true) {
            $next = $selected
            switch ([Console]::ReadKey($true).Key) {
                UpArrow   { $next = ($selected + $choices.Count - 1) % $choices.Count }
                DownArrow { $next = ($selected + 1) % $choices.Count }
                Enter     { return $actions[$selected] }
                Escape    { return 'exit' }
            }
            if ($next -ne $selected) {
                [Console]::SetCursorPosition(0, $top + $selected)
                [Console]::Write(' ')
                [Console]::SetCursorPosition(0, $top + $next)
                [Console]::Write('>')
                [Console]::SetCursorPosition(0, $bottom)
                $selected = $next
            }
        }
    }

    $status = ''
    $failed = $false
    while ($true) {
        $present = Test-Path -LiteralPath $installed -PathType Leaf
        $action = if ($present) { 'Удалить' } else { 'Установить' }
        $choice = Select-InstallerAction $action $status $failed
        [Console]::Clear()
        if ($choice -eq 'exit') { break }
        $page = if ($choice -eq 'test') { 'Проверка мыши' } else { $action }
        [Console]::WriteLine("Mouse Battery · $page`n")
        $failed = $false

        $temporary = Join-Path ([IO.Path]::GetTempPath()) ('mouse-battery-' + [guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $temporary | Out-Null
        $download = Join-Path $temporary 'x11-indicator.exe'
        $restart = $false
        try {
            if ($choice -eq 'manage' -and $present) {
                $null = Invoke-Indicator $installed '--quit' $temporary
                if (Test-Path -LiteralPath $startup) { Remove-Item -LiteralPath $startup }
                Remove-Item -LiteralPath $installed
                if (-not (Get-ChildItem -LiteralPath $installDir -Force)) { Remove-Item -LiteralPath $installDir }
                $status = 'Mouse Battery удалена.'
                continue
            }

            Write-Host 'Загрузка последнего релиза…'
            Invoke-WebRequest -UseBasicParsing -Uri "$base/x11-indicator-windows-x86_64.exe" -OutFile $download
            if ($choice -eq 'test') {
                if ($present -and (Get-Process -Name x11-indicator -ErrorAction SilentlyContinue | Where-Object Path -EQ $installed)) {
                    $null = Invoke-Indicator $installed '--quit' $temporary
                    $restart = $true
                }
                Write-Host 'Закройте фирменную программу мыши, снимите мышь с зарядки и пошевелите ею. Если у вас X11, смотрите на подсветку.'
                $output = @(Invoke-Indicator $download '--test' $temporary)
                $result = if ($present) { 'Проверка мыши завершена.' } else { 'Если проверка прошла, выберите «Установить».' }
                $status = ($output + $result) -join "`n"
                continue
            }

            New-Item -ItemType Directory -Path $installDir -Force | Out-Null
            Move-Item -LiteralPath $download -Destination $installed
            try {
                $shell = New-Object -ComObject WScript.Shell
                $shortcut = $shell.CreateShortcut($startup)
                $shortcut.TargetPath = $installed
                $shortcut.WorkingDirectory = $installDir
                $shortcut.Save()
                Start-Process -FilePath $installed -WindowStyle Hidden
            } catch {
                if (Test-Path -LiteralPath $startup) { Remove-Item -LiteralPath $startup }
                Remove-Item -LiteralPath $installed
                throw
            }
            $status = 'Mouse Battery установлена и добавлена в автозапуск.'
        } catch {
            $status = $_.Exception.Message
            $failed = $true
        } finally {
            if ($restart) { Start-Process -FilePath $installed -WindowStyle Hidden }
            if (Test-Path -LiteralPath $download) { Remove-Item -LiteralPath $download -ErrorAction SilentlyContinue }
            foreach ($name in 'stdout.txt','stderr.txt') {
                $file = Join-Path $temporary $name
                if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file -ErrorAction SilentlyContinue }
            }
            Remove-Item -LiteralPath $temporary -ErrorAction SilentlyContinue
        }
    }
}
