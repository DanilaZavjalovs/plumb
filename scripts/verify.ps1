# Builds and tests plumb and saves the complete output to verify-output.txt.
# Paste that file (or its last ~150 lines) into the chat when something fails.
# Run from the plumb directory:  powershell -File scripts\verify.ps1
Set-Location (Join-Path $PSScriptRoot "..")
$out = "verify-output.txt"
# cmd handles the redirection, so native stderr is captured as plain text.
cmd /c "echo === versions === > $out"
cmd /c "rustc --version >> $out 2>&1"
cmd /c "cargo --version >> $out 2>&1"
cmd /c "git --version >> $out 2>&1"
cmd /c "echo. >> $out"
cmd /c "echo === cargo build === >> $out"
cmd /c "cargo build >> $out 2>&1"
cmd /c "echo. >> $out"
cmd /c "echo === cargo test --no-fail-fast === >> $out"
cmd /c "cargo test --no-fail-fast >> $out 2>&1"
cmd /c "echo === done === >> $out"
$lines = (Get-Content $out).Count
Write-Host "Saved to $out ($lines lines)."
Select-String -Path $out -Pattern "^error","^test result","FAILED","panicked" | Select-Object -First 20 | ForEach-Object { $_.Line }
