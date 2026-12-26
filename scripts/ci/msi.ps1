# Read, and for a test change, a Windows Installer package: functions for
# smoke-setup.ps1. Through WindowsInstaller.Installer, which every Windows has.
# Nothing here installs or removes anything.

# The action that New-FailingMsi adds.
$FailingAction = 'SkyNetTestFailure'

function Invoke-Com {
    param($Object, [string]$Name, [Reflection.BindingFlags]$Kind, [object[]]$Arguments = @())
    # The object has no type information, so PowerShell cannot call it directly.
    # (Nor does it take PowerShell's wrapped values, such as $_.)
    $plain = [object[]]::new($Arguments.Count)
    for ($i = 0; $i -lt $plain.Count; $i++) { $plain[$i] = $Arguments[$i].PSObject.BaseObject }
    return , $Object.GetType().InvokeMember($Name, $Kind, $null, $Object, $plain)
}

# Run $Do with the open database; the file is let go afterwards. $Mode: 0 reads, 1 writes at Commit.
function Use-MsiDatabase {
    param([string]$Path, [int]$Mode, [scriptblock]$Do)
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $database = $null
    try {
        $database = Invoke-Com $installer 'OpenDatabase' InvokeMethod @($Path, $Mode)
        & $Do $database
        if ($Mode -ne 0) { $null = Invoke-Com $database 'Commit' InvokeMethod }
    } finally {
        foreach ($o in $database, $installer) {
            if ($null -ne $o) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($o) }
        }
    }
}

# Run SQL; each row as an array of strings.
function Invoke-MsiSql {
    param($Database, [string]$Sql, [int]$Columns = 0)
    $view = Invoke-Com $Database 'OpenView' InvokeMethod @($Sql)
    try {
        $null = Invoke-Com $view 'Execute' InvokeMethod
        while ($Columns -gt 0) {
            $row = Invoke-Com $view 'Fetch' InvokeMethod
            if ($null -eq $row) { break }
            , @(1..$Columns | ForEach-Object { Invoke-Com $row 'StringData' GetProperty @($_) })
            [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($row)
        }
        $null = Invoke-Com $view 'Close' InvokeMethod
    } finally {
        [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($view)
    }
}

function Get-MsiProperty {
    param([string]$Path, [string]$Name)
    $rows = @(Use-MsiDatabase $Path 0 { param($db) Invoke-MsiSql $db "SELECT ``Value`` FROM ``Property`` WHERE ``Property`` = '$Name'" 1 })
    if ($rows.Count -eq 0) { throw "$Path has no property $Name" }
    return $rows[0][0]
}

# The versions of this user's installed products with that UpgradeCode.
function Get-RelatedProductVersion {
    param([string]$UpgradeCode)
    $installer = New-Object -ComObject WindowsInstaller.Installer
    try {
        $codes = Invoke-Com $installer 'RelatedProducts' GetProperty @($UpgradeCode)
        $count = Invoke-Com $codes 'Count' GetProperty
        for ($i = 0; $i -lt $count; $i++) {
            $code = Invoke-Com $codes 'Item' GetProperty @($i)
            Invoke-Com $installer 'ProductInfo' GetProperty @($code, 'VersionString')
        }
    } finally {
        [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($installer)
    }
}

# An older version must be removed between InstallInitialize and InstallFinalize,
# where a failed or cancelled upgrade rolls the removal back. Anywhere before
# that, the old version is gone for good.
function Assert-RemovalInTransaction {
    param([string]$Path)
    $order = @{}
    Use-MsiDatabase $Path 0 { param($db) Invoke-MsiSql $db 'SELECT `Action`, `Sequence` FROM `InstallExecuteSequence`' 2 } |
        ForEach-Object { if ($_[1]) { $order[$_[0]] = [int]$_[1] } }
    $begin, $remove, $files, $end = 'InstallInitialize', 'RemoveExistingProducts', 'InstallFiles', 'InstallFinalize' |
        ForEach-Object { if (-not $order.ContainsKey($_)) { throw "$Path has no $_" }; $order[$_] }
    Write-Host "InstallInitialize $begin, RemoveExistingProducts $remove, InstallFiles $files, InstallFinalize $end"
    if (-not ($begin -lt $remove -and $remove -lt $files -and $files -lt $end)) {
        throw 'the old version is removed outside the transaction: a failed upgrade would leave no SkyNet (MajorUpgrade Schedule)'
    }
}

# A copy of an MSI whose install fails at its last step, after the older
# version was removed and the new files were copied.
function New-FailingMsi {
    param([string]$Source, [string]$Path)
    Copy-Item $Source $Path -Force
    Use-MsiDatabase $Path 1 {
        param($db)
        # 1058: a program started in a folder of the package (34), when the
        # install script runs (1024); its exit code counts.
        Invoke-MsiSql $db "INSERT INTO ``CustomAction`` (``Action``, ``Type``, ``Source``, ``Target``) VALUES ('$FailingAction', 1058, 'INSTALLFOLDER', 'cmd.exe /c exit 1')"
        $last = [int](Invoke-MsiSql $db "SELECT ``Sequence`` FROM ``InstallExecuteSequence`` WHERE ``Action`` = 'InstallFinalize'" 1)[0]
        Invoke-MsiSql $db "INSERT INTO ``InstallExecuteSequence`` (``Action``, ``Condition``, ``Sequence``) VALUES ('$FailingAction', 'NOT REMOVE', $($last - 1))"
    }
}
