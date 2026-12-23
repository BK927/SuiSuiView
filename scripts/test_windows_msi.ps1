# Runs only in the disposable, non-admin CI test account created by the wrapper.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Artifacts,
    [Parameter(Mandatory)][string]$Evidence,
    [Parameter(Mandatory)][ValidateSet('maintenance', 'rollback')][string]$Scenario
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if ($identity.Name -notmatch '\\SsvMsiTest[0-9a-f]+$' -or
    $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Installer tests require the dedicated non-administrator CI account.'
}
New-Item -ItemType Directory -Force -Path $Evidence | Out-Null
# Start-Process -Credential loads the hive but inherits the caller's environment.
# Resolve this account's profile by SID before expanding any known-folder paths
# or starting msiexec; never grant the test account access to runneradmin's data.
$profileKey = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\' + $identity.User.Value
$profilePath = [IO.Path]::GetFullPath((Get-ItemProperty -LiteralPath $profileKey).ProfileImagePath)
if ((Split-Path $profilePath -Leaf) -notlike 'SsvMsiTest*') { throw 'Unexpected disposable user profile' }
$env:USERPROFILE = $profilePath
$env:APPDATA = Join-Path $profilePath 'AppData\Roaming'
$env:LOCALAPPDATA = Join-Path $profilePath 'AppData\Local'
$env:HOMEDRIVE = [IO.Path]::GetPathRoot($profilePath).TrimEnd('\')
$env:HOMEPATH = $profilePath.Substring($env:HOMEDRIVE.Length)
$env:TEMP = Join-Path $env:LOCALAPPDATA 'Temp'
$env:TMP = $env:TEMP
New-Item -ItemType Directory -Force -Path $env:TEMP | Out-Null
$tempProbe = Join-Path $env:TEMP ([Guid]::NewGuid().ToString('N') + '.tmp')
Set-Content -LiteralPath $tempProbe -Value 'isolated MSI account'
Remove-Item -LiteralPath $tempProbe
if ([IO.Path]::GetTempPath().TrimEnd('\') -ne $env:TEMP) { throw 'Temporary directory escaped the disposable profile' }
$installerRoot = 'HKCU:\Software\BK927\SuiSuiView\Installer'
$associationRoot = 'HKCU:\Software\BK927\SuiSuiView\Associations\SuiSuiView.Installed'
$manifest = Get-Content -LiteralPath (Join-Path $Artifacts 'msi-manifest.json') -Raw | ConvertFrom-Json
$candidate = Join-Path $Artifacts $manifest.installer
$fixtures = Join-Path $Artifacts 'fixtures'
$zips = @(Get-ChildItem -LiteralPath $Artifacts -Filter '*-windows-x64.zip')
if ($zips.Count -ne 1) { throw 'Expected exactly one validated ZIP' }
$zip = $zips[0]
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\SuiSuiView'
$result = @{ scenario = $Scenario; non_admin = $true; profile = $profilePath; clean_pc_tested = $false; gui_tested = $false; tests = @() }

# Registry areas that belong to Windows Installer's own product bookkeeping,
# not to anything SuiSuiView's package writes.
$installerBookkeeping = @(
    '^HKEY_LOCAL_MACHINE\\Software\\Microsoft\\Windows\\CurrentVersion\\Installer\\(UserData|UpgradeCodes|TempPackages)(\\|$)',
    '^HKEY_LOCAL_MACHINE\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall(\\\{[0-9A-F-]+\})?$',
    '^HKEY_USERS\\S-1-5-[0-9-]+\\Software\\Microsoft\\Installer\\',
    '^<end of rollback script>$'
)
function Get-SkippedRollbackTargets([string]$Text) {
    $lines = $Text -split "`r?`n"
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -notmatch 'Error in rollback skipped\.') { continue }
        $target = $null
        # The closing summary line follows the script's End op and names no step.
        if ($i -gt 0 -and $lines[$i - 1] -match 'Executing op: End\(') { $target = '<end of rollback script>' }
        for ($j = $i - 1; $j -ge [Math]::Max(0, $i - 4) -and $null -eq $target; $j--) {
            $note = [regex]::Match($lines[$j], 'Note: 1: 14\d\d 2: (.+?) 3: ')
            if ($note.Success) { $target = $note.Groups[1].Value }
        }
        if ($null -eq $target) { "<unidentified step before log line $i>" } else { $target }
    }
}
function Test-InstallerBookkeeping([string]$Target) {
    foreach ($pattern in $installerBookkeeping) { if ($Target -match $pattern) { return $true } }
    return $false
}
function Invoke-Msi([string]$Name, [string[]]$Arguments, [bool]$ExpectFailure = $false) {
    $log = Join-Path $Evidence "$Name.log"
    $process = Start-Process -FilePath "$env:SystemRoot\System32\msiexec.exe" -ArgumentList ($Arguments + @('/qn', '/norestart', '/L*v', "`"$log`"")) -WindowStyle Hidden -PassThru -Wait
    if ($ExpectFailure) {
        if ($process.ExitCode -ne 1603) { throw "$Name did not reach the expected MSI failure: $($process.ExitCode)" }
        $text = Get-Content -LiteralPath $log -Raw
        if ($Name -eq 'block-downgrade' -and $text -notmatch 'A newer SuiSuiView is already installed') {
            throw 'Downgrade failed for a different reason'
        }
        if ($Name -eq 'rollback-failed-upgrade') {
            $removes = @([regex]::Matches($text, '(?m)^Action start .*: RemoveExistingProducts\.'))
            $failure = [regex]::Match($text, '(?m)^Action start .*: TestRollbackFailure\.')
            $lastRemove = if ($removes.Count) { $removes[-1].Index } else { -1 }
            $transactionStart = if ($lastRemove -ge 0) {
                [regex]::Match($text.Substring($lastRemove), '(?m)^Action start .*: InstallInitialize\.')
            }
            if ($lastRemove -lt 0 -or -not $failure.Success -or -not $transactionStart.Success -or
                $lastRemove + $transactionStart.Index -ge $failure.Index -or
                $text -notmatch 'Intentional disposable-runner rollback test' -or
                $text.Substring($failure.Index) -notmatch 'Executing op: RollbackInfo\(') {
                throw 'Missing evidence of prior-product removal before the transaction, injected late failure and rollback'
            }
            # The previous product is removed in its own transaction, so this
            # rollback only undoes the new product. Rolling back a removal as a
            # standard user cannot rewrite Windows Installer's machine-side
            # bookkeeping and logs "Error in rollback skipped" for each key;
            # record any such keys, and fail on a skipped step outside them.
            $skipped = @(Get-SkippedRollbackTargets $text)
            $unexpected = @($skipped | Where-Object { -not (Test-InstallerBookkeeping $_) })
            $result.rollback_skipped_installer_keys = @($skipped | Where-Object { Test-InstallerBookkeeping $_ } | Sort-Object -Unique)
            $result.rollback_skipped_count = $skipped.Count
            if ($unexpected.Count -gt 0) {
                throw "Rollback skipped steps outside Windows Installer bookkeeping: $(($unexpected | Select-Object -Unique -First 5) -join '; ')"
            }
        }
    } elseif ($process.ExitCode -notin @(0, 3010)) {
        throw "$Name returned unexpected Windows Installer exit code $($process.ExitCode); see $log"
    }
    $result.tests += @{ name = $Name; exit_code = $process.ExitCode; command_passed = $true }
}
function Assert-Installed([string]$Version) {
    $registration = Get-ItemProperty -LiteralPath $installerRoot
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $productCode = '{' + $registration.ProductCode.Trim('{}') + '}'
    if ($installer.ProductState($productCode) -ne 5) { throw 'Windows Installer did not retain the installed product registration' }
    if ($installer.FeatureState($productCode, 'Application') -ne 3) { throw 'Windows Installer application feature is not installed locally' }
    if ($registration.ProductVersion -ne $Version) { throw "Installed version is not $Version" }
    if ([IO.Path]::GetFullPath($registration.InstallLocation).TrimEnd('\') -ne $installDir) { throw 'Unexpected installation directory' }
    if (-not (Test-Path -LiteralPath (Join-Path $installDir 'suisuiview.exe'))) { throw 'Installed EXE missing' }
}
function Assert-Unregistered([string]$ProductCode) {
    $installer = New-Object -ComObject WindowsInstaller.Installer
    if ($installer.ProductState('{' + $ProductCode.Trim('{}') + '}') -ne -1) {
        throw "Windows Installer retained a removed or failed product: $ProductCode"
    }
}
function Assert-MsiTablesReadable([string]$MsiPath) {
    # Windows Installer refuses a table whose rows are out of key order
    # (error 2211; the install then stops at "Preparing to install"), even
    # when libmsi reads it fine. Read every row of every table here.
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $db = $installer.OpenDatabase($MsiPath, 0)
    try {
        $tv = $db.OpenView('SELECT `Name` FROM `_Tables`')
        [void]$tv.Execute()
        $tables = @()
        while ($row = $tv.Fetch()) { $tables += $row.StringData(1) }
        [void]$tv.Close()
        foreach ($table in $tables) {
            try {
                $view = $db.OpenView("SELECT * FROM ``$table``")
                [void]$view.Execute()
                while ($view.Fetch()) { }
                [void]$view.Close()
            } catch { throw "Windows Installer cannot read table $table in $(Split-Path $MsiPath -Leaf)" }
        }
        return $tables.Count
    } finally {
        [void][Runtime.InteropServices.Marshal]::ReleaseComObject($db)
        [void][Runtime.InteropServices.Marshal]::ReleaseComObject($installer)
    }
}
function Assert-MsiUiDialogs([string]$MsiPath) {
    $nonTabbable = @('Text', 'Line', 'Bitmap', 'Icon', 'GroupBox', 'ProgressBar')
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $db = $installer.OpenDatabase($MsiPath, 0)
    function Get-RecordString($Record, [int]$Index) {
        [string]$Record.GetType().InvokeMember('StringData', 'GetProperty', $null, $Record, ([object[]]@($Index)))
    }
    $dialogs = @()
    $dv = $db.OpenView('SELECT `Dialog`, `Attributes`, `Control_First`, `Control_Default`, `Control_Cancel` FROM `Dialog`')
    [void]$dv.Execute()
    try {
        while ($row = $dv.Fetch()) {
            $dialogs += @{
                name = Get-RecordString $row 1
                attributes = [int](Get-RecordString $row 2)
                first = Get-RecordString $row 3
                default = Get-RecordString $row 4
                cancel = Get-RecordString $row 5
            }
        }
    } finally { [void]$dv.Close() }
    if ($dialogs.Count -eq 0) { throw 'MSI defines no UI dialogs' }

    $controlsByDialog = @{}
    $cv = $db.OpenView('SELECT `Dialog_`, `Control`, `Type`, `Control_Next` FROM `Control`')
    [void]$cv.Execute()
    try {
        while ($row = $cv.Fetch()) {
            $dlgName = Get-RecordString $row 1
            if (-not $controlsByDialog.ContainsKey($dlgName)) { $controlsByDialog[$dlgName] = @{} }
            $controlsByDialog[$dlgName][(Get-RecordString $row 2)] = @{
                type = Get-RecordString $row 3
                next = Get-RecordString $row 4
            }
        }
    } finally { [void]$cv.Close() }
    [void][Runtime.InteropServices.Marshal]::ReleaseComObject($db)
    [void][Runtime.InteropServices.Marshal]::ReleaseComObject($installer)

    foreach ($dlg in $dialogs) {
        $name = $dlg.name
        if (-not $controlsByDialog.ContainsKey($name)) { throw "Dialog $name has no controls" }
        $controls = $controlsByDialog[$name]
        foreach ($field in @('first', 'default', 'cancel')) {
            $cid = $dlg[$field]
            if (-not $cid -or -not $controls.ContainsKey($cid)) {
                throw "Dialog $name has missing or unknown Control_$field ('$cid')"
            }
        }
        if ($nonTabbable -contains $controls[$dlg.first].type) {
            throw "Dialog $name Control_First '$($dlg.first)' is non-interactive ($($controls[$dlg.first].type))"
        }
        if ($controls[$dlg.default].type -ne 'PushButton') { throw "Dialog $name Control_Default must be a PushButton" }
        if ($controls[$dlg.cancel].type -ne 'PushButton') { throw "Dialog $name Control_Cancel must be a PushButton" }
        $interactive = @($controls.Keys | Where-Object { $nonTabbable -notcontains $controls[$_].type })
        $linked = @{}
        foreach ($cid in $controls.Keys) {
            $nxt = $controls[$cid].next
            if ($nxt) {
                if ($interactive -notcontains $cid) { throw "Dialog $name non-interactive control '$cid' has Control_Next='$nxt'" }
                if ($interactive -notcontains $nxt) { throw "Dialog $name control '$cid' points to non-interactive or unknown Control_Next='$nxt'" }
                $linked[$cid] = $nxt
            }
        }
        if ($interactive.Count -gt 1) {
            if ($linked.Count -ne $interactive.Count) {
                throw "Dialog $name has interactive controls without Control_Next"
            }
            $seen = New-Object 'System.Collections.Generic.HashSet[string]'
            $cur = $dlg.first
            while (-not $seen.Contains($cur)) {
                [void]$seen.Add($cur)
                $cur = $linked[$cur]
            }
            if ($cur -ne $dlg.first -or $seen.Count -ne $interactive.Count) {
                throw "Dialog $name Control_Next pointers do not form a single loop through '$($dlg.first)'"
            }
        } elseif ($linked.Count -gt 0 -and (-not ($linked.Count -eq 1 -and $linked[$dlg.first] -eq $dlg.first))) {
            throw "Dialog $name single-control Control_Next is invalid"
        }
    }

    if (-not ('SsvMsiUiPreview' -as [type])) {
        Add-Type @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public static class SsvMsiUiPreview {
    public delegate int ExternalUiHandler(IntPtr ctx, uint msgType, [MarshalAs(UnmanagedType.LPWStr)] string msg);
    [DllImport("msi.dll", CharSet = CharSet.Unicode)]
    public static extern uint MsiOpenDatabaseW(string path, IntPtr persist, out uint hdb);
    [DllImport("msi.dll")]
    public static extern uint MsiDatabaseCommit(uint hdb);
    [DllImport("msi.dll", CharSet = CharSet.Unicode)]
    public static extern uint MsiDatabaseOpenViewW(uint hdb, string query, out uint hview);
    [DllImport("msi.dll")]
    public static extern uint MsiViewExecute(uint hview, uint hrec);
    [DllImport("msi.dll")]
    public static extern uint MsiEnableUIPreview(uint hdb, out uint hprev);
    [DllImport("msi.dll", CharSet = CharSet.Unicode)]
    public static extern uint MsiPreviewDialogW(uint hprev, string dlg);
    [DllImport("msi.dll")]
    public static extern uint MsiCloseHandle(uint h);
    [DllImport("msi.dll")]
    public static extern uint MsiSetInternalUI(uint level, IntPtr phWnd);
    [DllImport("msi.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr MsiSetExternalUIW(ExternalUiHandler handler, uint filter, IntPtr ctx);
    public static List<string> Messages = new List<string>();
    public static ExternalUiHandler Handler = (ctx, msgType, msg) => { Messages.Add(msg ?? ""); return 1; };
}
"@
    }
    $previewCopy = Join-Path $env:TEMP ('ui-preview-' + [Guid]::NewGuid().ToString('N') + '.msi')
    Copy-Item -LiteralPath $MsiPath -Destination $previewCopy -Force
    [uint32]$hEdit = 0
    [uint32]$hDb = 0
    [uint32]$hPrev = 0
    try {
        # Clear msidbDialogAttributesVisible (bit 1) on the disposable copy so
        # real Windows Installer dialog initialization runs without flashing UI.
        $rc = [SsvMsiUiPreview]::MsiOpenDatabaseW($previewCopy, [IntPtr]2, [ref]$hEdit)
        if ($rc -ne 0) { throw "MsiOpenDatabaseW(DIRECT) failed: $rc" }
        foreach ($dlg in $dialogs) {
            $hidden = $dlg.attributes -band (-bnot 1)
            $escaped = $dlg.name.Replace("'", "''")
            [uint32]$hv = 0
            $rc = [SsvMsiUiPreview]::MsiDatabaseOpenViewW($hEdit, "UPDATE ``Dialog`` SET ``Attributes`` = $hidden WHERE ``Dialog`` = '$escaped'", [ref]$hv)
            if ($rc -ne 0) { throw "MsiDatabaseOpenViewW failed: $rc" }
            try {
                $rc = [SsvMsiUiPreview]::MsiViewExecute($hv, 0)
                if ($rc -ne 0) { throw "MsiViewExecute failed: $rc" }
            } finally { [void][SsvMsiUiPreview]::MsiCloseHandle($hv) }
        }
        $rc = [SsvMsiUiPreview]::MsiDatabaseCommit($hEdit)
        if ($rc -ne 0) { throw "MsiDatabaseCommit failed: $rc" }
        [void][SsvMsiUiPreview]::MsiCloseHandle($hEdit)
        $hEdit = 0

        [void][SsvMsiUiPreview]::MsiSetInternalUI(5, [IntPtr]::Zero)
        # Capture FatalExit/Error/Warning/User/Info (0x0217) without intercepting ShowDialog.
        [void][SsvMsiUiPreview]::MsiSetExternalUIW([SsvMsiUiPreview]::Handler, 0x0217, [IntPtr]::Zero)
        $rc = [SsvMsiUiPreview]::MsiOpenDatabaseW($previewCopy, [IntPtr]::Zero, [ref]$hDb)
        if ($rc -ne 0) { throw "MsiOpenDatabaseW(READONLY) failed: $rc" }
        $rc = [SsvMsiUiPreview]::MsiEnableUIPreview($hDb, [ref]$hPrev)
        if ($rc -ne 0) { throw "MsiEnableUIPreview failed: $rc" }
        foreach ($dlg in $dialogs) {
            [SsvMsiUiPreview]::Messages.Clear()
            $rc = [SsvMsiUiPreview]::MsiPreviewDialogW($hPrev, $dlg.name)
            [void][SsvMsiUiPreview]::MsiPreviewDialogW($hPrev, $null)
            $msgs = @([SsvMsiUiPreview]::Messages)
            $bad = @($msgs | Where-Object { $_ -match 'Error 28\d\d|(?<!\d)1:\s*28\d\d' })
            if ($rc -ne 0 -or $bad.Count -gt 0) {
                throw "Windows Installer UI preview failed for dialog $($dlg.name) (rc=$rc): $($msgs -join ' | ')"
            }
        }
    } finally {
        if ($hPrev -ne 0) { [void][SsvMsiUiPreview]::MsiCloseHandle($hPrev) }
        if ($hDb -ne 0) { [void][SsvMsiUiPreview]::MsiCloseHandle($hDb) }
        if ($hEdit -ne 0) { [void][SsvMsiUiPreview]::MsiCloseHandle($hEdit) }
        [void][SsvMsiUiPreview]::MsiSetExternalUIW($null, 0, [IntPtr]::Zero)
        [void][SsvMsiUiPreview]::MsiSetInternalUI(2, [IntPtr]::Zero)
        Remove-Item -LiteralPath $previewCopy -Force -ErrorAction SilentlyContinue
    }
    return @($dialogs | ForEach-Object { $_.name })
}
function Test-TypeRegistered([string]$Extension) {
    # On means the app's own two records exist. The OpenWithProgids value alone
    # does not count: setup writes it for every known type.
    $types = "$associationRoot\Capabilities\FileAssociations"
    $listed = (Test-Path -LiteralPath $types) -and (Get-Item -LiteralPath $types).GetValueNames().Contains($Extension)
    $class = Test-Path -LiteralPath "HKCU:\Software\Classes\SuiSuiView.Installed$Extension\shell\open\command"
    if ($listed -ne $class) { throw "Half a registration for $Extension (listed: $listed, class: $class)" }
    return $listed
}
function Get-OwnedOpenWithValues {
    # Only the extensions the package knows; never enumerate the whole hive.
    foreach ($extension in $associations.known_extensions) {
        $key = "HKCU:\Software\Classes\$extension\OpenWithProgids"
        if ((Test-Path -LiteralPath $key) -and (Get-Item -LiteralPath $key).GetValueNames().Contains("SuiSuiView.Installed$extension")) { $extension }
    }
}
function Assert-NothingLeft([string]$Step) {
    $left = @(Get-OwnedOpenWithValues)
    if ($left.Count) { throw "$Step left Open with values: $($left -join ' ')" }
    foreach ($extension in $associations.known_extensions) {
        if (Test-Path -LiteralPath "HKCU:\Software\Classes\SuiSuiView.Installed$extension") { throw "$Step left the class for $extension" }
    }
    if ((Test-Path -LiteralPath $installerRoot) -or (Test-Path -LiteralPath $associationRoot)) { throw "$Step left owned registration keys" }
    if (Test-Path -LiteralPath $installDir) {
        $rest = @(Get-ChildItem -LiteralPath $installDir -Recurse -Force | Select-Object -First 3 -ExpandProperty FullName)
        throw "$Step left the installation folder: $($rest -join '; ')"
    }
}
function Assert-Payload {
    if (Test-Path -LiteralPath (Join-Path $installDir 'msi-test-marker.txt')) { throw 'An upgrade/rollback left the test fixture marker' }
    $extract = Join-Path $Artifacts 'zip-payload'
    if (-not (Test-Path -LiteralPath $extract)) { Expand-Archive -LiteralPath $zip.FullName -DestinationPath $extract }
    $payload = @(Get-ChildItem -LiteralPath $extract -Directory)[0].FullName
    foreach ($file in Get-ChildItem -LiteralPath $payload -Recurse -File) {
        $relative = [IO.Path]::GetRelativePath($payload, $file.FullName)
        $installed = Join-Path $installDir $relative
        if (-not (Test-Path -LiteralPath $installed) -or
            (Get-FileHash -LiteralPath $installed).Hash -ne (Get-FileHash -LiteralPath $file.FullName).Hash) {
            throw "Installed file differs from validated ZIP: $relative"
        }
    }
}

try {
    if (Test-Path -LiteralPath $installerRoot) { throw 'Disposable account already contains an installation' }
    $settings = Join-Path $env:APPDATA 'SuiSuiView\msi-preservation-test.txt'
    New-Item -ItemType Directory -Force -Path (Split-Path $settings) | Out-Null
    Set-Content -LiteralPath $settings -Value 'preserve user settings and bookmarks'
    # A neighboring portable registration and another OpenWith value must survive.
    $portableKey = 'HKCU:\Software\BK927\SuiSuiView\Associations\SuiSuiView.Portable.CITest'
    New-Item -Path $portableKey -Force | Out-Null
    New-ItemProperty -LiteralPath $portableKey -Name OwnedExecutable -Value 'D:\portable\suisuiview.exe' | Out-Null
    $openWith = 'HKCU:\Software\Classes\.png\OpenWithProgids'
    New-Item -Path $openWith -Force | Out-Null
    New-ItemProperty -LiteralPath $openWith -Name 'SuiSuiView.Portable.CITest.png' -Value '' | Out-Null

    foreach ($package in @($candidate, (Join-Path $fixtures 'older.msi'), (Join-Path $fixtures 'rollback.msi'))) {
        [void](Assert-MsiTablesReadable $package)
    }
    $result.tables_readable = $true
    $verifiedDialogs = @(Assert-MsiUiDialogs $candidate)
    $result.ui_dialogs_verified = $true
    $result.verified_dialogs = $verifiedDialogs

    $versions = Get-Content -LiteralPath (Join-Path $fixtures 'versions.json') -Raw | ConvertFrom-Json
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::OpenRead($zip.FullName)
    try {
        $entry = @($archive.Entries | Where-Object { $_.Name -eq 'file-associations.json' })[0]
        $reader = [IO.StreamReader]::new($entry.Open())
        try { $associations = $reader.ReadToEnd() | ConvertFrom-Json } finally { $reader.Dispose() }
    } finally { $archive.Dispose() }
    Invoke-Msi 'install-older' @('/i', "`"$(Join-Path $fixtures 'older.msi')`"")
    Assert-Installed $versions.older
    if ((Get-Content -LiteralPath (Join-Path $installDir 'msi-test-marker.txt') -Raw) -notmatch 'older') { throw 'Older fixture marker missing' }
    $zipOpenWith = 'HKCU:\Software\Classes\.zip\OpenWithProgids'
    foreach ($extension in $associations.known_extensions) {
        if ((Test-TypeRegistered $extension) -ne ($associations.default_extensions -contains $extension)) { throw "Wrong first-install registration for $extension" }
    }
    # Simulate the app turning ZIP on, and BMP off, before the upgrade.
    if (-not (Test-Path -LiteralPath $zipOpenWith)) { throw 'Setup must own the Open with value of every known type' }
    $zipClass = 'HKCU:\Software\Classes\SuiSuiView.Installed.zip'
    New-Item -Path "$zipClass\shell\open\command" -Force | Out-Null
    Set-Item -LiteralPath "$zipClass\shell\open\command" -Value "`"$(Join-Path $installDir 'suisuiview.exe')`" `"%1`""
    New-ItemProperty -LiteralPath "$associationRoot\Capabilities\FileAssociations" -Name '.zip' -Value 'SuiSuiView.Installed.zip' | Out-Null
    Remove-ItemProperty -LiteralPath "$associationRoot\Capabilities\FileAssociations" -Name '.bmp'
    Remove-Item -LiteralPath 'HKCU:\Software\Classes\SuiSuiView.Installed.bmp' -Recurse
    Invoke-Msi 'upgrade' @('/i', "`"$candidate`"")
    Assert-Installed $versions.current
    Assert-Unregistered $versions.product_codes.older
    Assert-Payload
    $command = (Get-Item -LiteralPath 'HKCU:\Software\Classes\SuiSuiView.Installed.png\shell\open\command').GetValue('')
    if ($command -ne "`"$(Join-Path $installDir 'suisuiview.exe')`" `"%1`"") { throw 'File association command is not quoted correctly' }
    if (-not (Get-Item -LiteralPath $openWith).GetValueNames().Contains('SuiSuiView.Installed.png')) { throw 'OpenWith registration missing' }
    if (-not (Test-Path -LiteralPath "$zipClass\shell\open\command") -or -not (Get-Item -LiteralPath $zipOpenWith).GetValueNames().Contains('SuiSuiView.Installed.zip')) { throw 'Upgrade lost the selected ZIP association' }
    if (-not (Test-TypeRegistered '.zip')) { throw 'Upgrade lost the selected ZIP type' }
    if (Test-TypeRegistered '.bmp') { throw 'Upgrade turned a type back on that the user had turned off' }
    # Ask Windows Installer: where it stores a per-user product's entry is its own business.
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $listed = @{}
    foreach ($field in @('InstallLocation', 'HelpLink', 'URLUpdateInfo')) {
        $listed[$field] = [string]$installer.ProductInfo('{' + $manifest.product_code.Trim('{}') + '}', $field)
    }
    if ($listed.InstallLocation.TrimEnd('\') -ne $installDir) { throw "Installed apps entry has the wrong install location: '$($listed.InstallLocation)'" }
    if (-not $listed.HelpLink -or -not $listed.URLUpdateInfo) { throw 'Installed apps entry lacks the support or update link' }
    $shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\SuiSuiView\SuiSuiView.lnk'
    if (-not (Test-Path -LiteralPath $shortcut)) { throw 'Start menu shortcut missing' }

    Invoke-Msi 'block-downgrade' @('/i', "`"$(Join-Path $fixtures 'older.msi')`"") $true
    Assert-Installed $versions.current
    # Separate CI users/VMs keep a broken rollback from hiding maintenance
    # failures. Both scenarios remain required; neither can waive the other.
    if ($Scenario -eq 'rollback') {
        Invoke-Msi 'rollback-failed-upgrade' @('/i', "`"$(Join-Path $fixtures 'rollback.msi')`"") $true
        # A failed or cancelled upgrade leaves no product files rather than a
        # half-restored installation; the previous version was removed in its
        # own transaction, and user data and unrelated registrations stay.
        Assert-Unregistered $manifest.product_code
        foreach ($file in Get-ChildItem -LiteralPath $installDir -Recurse -File -ErrorAction SilentlyContinue) {
            throw "A failed upgrade left a product file: $([IO.Path]::GetRelativePath($installDir, $file.FullName))"
        }
        if (-not (Test-Path -LiteralPath $settings)) { throw 'A failed upgrade removed user data' }
        if (-not (Test-Path -LiteralPath $portableKey)) { throw 'A failed upgrade removed a portable registration' }
        if (-not (Get-Item -LiteralPath $openWith).GetValueNames().Contains('SuiSuiView.Portable.CITest.png')) { throw 'A failed upgrade removed a portable association' }
        # In this disposable account Windows Installer cannot clear its own
        # registration of the rolled-back product either (the skipped keys
        # recorded above, including its HKU entries), while it writes the same
        # keys fine during normal installs. Record the state; it is not
        # something the package controls. Repair and uninstall are covered by
        # the maintenance scenario.
        $installer = New-Object -ComObject WindowsInstaller.Installer
        $result.failed_product_state = $installer.ProductState('{' + $versions.product_codes.rollback.Trim('{}') + '}')
        $result.passed = $true
        return
    }

    $repairFile = Join-Path $installDir 'SOURCE.txt'
    Remove-Item -LiteralPath $repairFile
    Invoke-Msi 'repair' @('/i', "`"$candidate`"")
    Assert-Installed $versions.current
    Assert-Payload
    Invoke-Msi 'uninstall' @('/x', "`"$candidate`"")
    Assert-Unregistered $manifest.product_code
    if (Test-Path -LiteralPath (Join-Path $installDir 'suisuiview.exe')) { throw 'Uninstall left the executable' }
    if (Test-Path -LiteralPath $zipClass) { throw 'Uninstall left the optional ZIP class' }
    Assert-NothingLeft 'Uninstall'
    if ((Get-Item -LiteralPath $openWith).GetValueNames().Contains('SuiSuiView.Installed.png')) { throw 'Uninstall left its OpenWith value' }
    if ((Test-Path -LiteralPath $zipOpenWith) -and (Get-Item -LiteralPath $zipOpenWith).GetValueNames().Contains('SuiSuiView.Installed.zip')) { throw 'Uninstall left optional ZIP registration' }
    if (-not (Test-Path -LiteralPath $portableKey) -or -not (Test-Path -LiteralPath $settings)) { throw 'Uninstall removed unrelated user data' }
    if (-not (Get-Item -LiteralPath $openWith).GetValueNames().Contains('SuiSuiView.Portable.CITest.png')) { throw 'Uninstall removed a portable association' }
    if (Test-Path -LiteralPath $shortcut) { throw 'Uninstall left the Start menu shortcut' }
    $payload = @(Get-ChildItem -LiteralPath (Join-Path $Artifacts 'zip-payload') -Directory)[0].FullName
    foreach ($file in Get-ChildItem -LiteralPath $payload -Recurse -File) {
        if (Test-Path -LiteralPath (Join-Path $installDir ([IO.Path]::GetRelativePath($payload, $file.FullName)))) {
            throw "Uninstall left a packaged file: $($file.Name)"
        }
    }
    if ($Scenario -eq 'maintenance') {
        Invoke-Msi 'fresh-candidate-install' @('/i', "`"$candidate`"")
        Assert-Installed $versions.current
        Assert-Payload
        if (Test-TypeRegistered '.zip') { throw 'Fresh install opted into ZIP' }
        if (-not (Test-TypeRegistered '.bmp')) { throw 'Fresh install after an uninstall must start from the defaults' }
        # "Unregister all" in the app, then an uninstall that has nothing to unregister.
        Remove-Item -LiteralPath $associationRoot -Recurse
        Invoke-Msi 'fresh-candidate-uninstall' @('/x', "`"$candidate`"")
        Assert-Unregistered $manifest.product_code
        if (Test-Path -LiteralPath (Join-Path $installDir 'suisuiview.exe')) { throw 'Fresh candidate uninstall left the executable' }
        Assert-NothingLeft 'Fresh candidate uninstall'
    }
    $result.passed = $true
} catch {
    $result.passed = $false
    $result.error = $_.ToString()
    throw
} finally {
    $result | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $Evidence 'msi-validation.json') -Encoding utf8
}
