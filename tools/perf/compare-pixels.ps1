# Compare previously captured, equally cropped client content. Ignore alpha.
param([Parameter(Mandatory)][string]$Reference,[Parameter(Mandatory)][string]$Actual)
$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Drawing;
public static class CompareContent {
    public static long Differences(string expected, string actual) {
        using (var a = new Bitmap(expected))
        using (var b = new Bitmap(actual)) {
            if (a.Size != b.Size) throw new ArgumentException("Different image sizes");
            long n=0;
            for (int y=0; y<a.Height; y++)
                for (int x=0; x<a.Width; x++)
                    if (((a.GetPixel(x,y).ToArgb() ^ b.GetPixel(x,y).ToArgb()) & 0xffffff) != 0) n++;
            return n;
        }
    }
}
'@
$count=[CompareContent]::Differences((Get-Item -LiteralPath $Reference).FullName,(Get-Item -LiteralPath $Actual).FullName)
Write-Output "RGB mismatches: $count"
if ($count) { throw 'Content differs' }
