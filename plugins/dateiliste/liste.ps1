[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ziel = if ($args.Count -gt 1 -and $args[1]) { $args[1] } else { $args[0] }
$out = Join-Path $ziel "file-list.txt"
$f = Get-ChildItem -LiteralPath $ziel -File | Where-Object { $_.Name -ne "file-list.txt" } | Sort-Object Name
$f | ForEach-Object { "{0}`t{1:N0} bytes`t{2:yyyy-MM-dd HH:mm}" -f $_.Name, $_.Length, $_.LastWriteTime } | Set-Content -LiteralPath $out -Encoding UTF8
"$($f.Count) files listed in file-list.txt"
