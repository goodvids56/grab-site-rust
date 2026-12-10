# Sample script to pause or resume all grab-site processes as your free disk
# space crosses a threshold value, for Windows.  Modify the values below.
#
# Run it from PowerShell with:
#   powershell -ExecutionPolicy Bypass -File pause_resume_grab_sites.ps1

# Default: 80GB
$LowDiskBytes = 80GB
$Drive = 'C'
$CheckIntervalSec = 60

Add-Type -Namespace GrabSite -Name Native -MemberDefinition @'
[DllImport("ntdll.dll")]
public static extern int NtSuspendProcess(IntPtr processHandle);
[DllImport("ntdll.dll")]
public static extern int NtResumeProcess(IntPtr processHandle);
'@

# The grab-site processes *we* paused, so that we (typically) don't resume
# grab-sites paused by something else, and don't pause one twice: Windows
# counts suspensions, so a process paused twice needs two resumes.
$paused = @{}

while ($true) {
	$left = (Get-PSDrive -Name $Drive -ErrorAction SilentlyContinue).Free
	if ($null -eq $left) {
		Write-Host "Could not read free space for drive ${Drive}:; skipping this check"
		Start-Sleep -Seconds $CheckIntervalSec
		continue
	}
	if ($paused.Count -gt 0 -and $left -ge $LowDiskBytes) {
		Write-Host "Disk OK, resuming all grab-sites"
		foreach ($p in $paused.Values) {
			if (-not $p.HasExited) {
				[void][GrabSite.Native]::NtResumeProcess($p.Handle)
			}
		}
		$paused.Clear()
	}
	if ($left -lt $LowDiskBytes) {
		Write-Host "Disk low, pausing all grab-sites"
		foreach ($p in Get-Process -Name grab-site -ErrorAction SilentlyContinue) {
			if ($paused.ContainsKey($p.Id)) {
				continue
			}
			try {
				[void][GrabSite.Native]::NtSuspendProcess($p.Handle)
				$paused[$p.Id] = $p
			} catch {
				Write-Host "Could not pause grab-site process $($p.Id): $_"
			}
		}
	}
	Write-Host -NoNewline ". "
	Start-Sleep -Seconds $CheckIntervalSec
}
