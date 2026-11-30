[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ziel = if ($args.Count -gt 1 -and $args[1]) { $args[1] } else { $args[0] }
$g = Get-ChildItem -LiteralPath $ziel -File -Recurse -ErrorAction SilentlyContinue | Group-Object Length | Where-Object Count -gt 1 | ForEach-Object { $_.Group } | Get-FileHash -Algorithm SHA256 | Group-Object Hash | Where-Object Count -gt 1
if (-not $g) { "No duplicates." } else { foreach ($x in $g) { $x.Group | ForEach-Object { $_.Path.Substring($ziel.Length).TrimStart("\") }; "" }; "$(@($g).Count) group(s) of identical files" }
