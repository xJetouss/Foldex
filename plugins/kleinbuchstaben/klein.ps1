[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$n = 0
foreach ($f in $args) {
  $i = Get-Item -LiteralPath $f
  $neu = $i.Name.ToLower()
  if ($neu -cne $i.Name) {
    # über einen Zwischennamen, damit es auch ohne Unterscheidung von Groß/Klein klappt
    $dir = [System.IO.Path]::GetDirectoryName($i.FullName.TrimEnd("\"))
    $tmp = Join-Path $dir ("foldex-" + [guid]::NewGuid().ToString())
    Rename-Item -LiteralPath $i.FullName -NewName (Split-Path $tmp -Leaf)
    Rename-Item -LiteralPath $tmp -NewName $neu
    $n++
  }
}
"$n item(s) renamed"
