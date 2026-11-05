$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$failure = 'Cannot access the Windows Task Scheduler'
try {
    $request = [Console]::In.ReadToEnd() | ConvertFrom-Json
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $sid = $identity.User.Value
    $name = $request.name + '.' + $sid
    $scheduler = New-Object -ComObject Schedule.Service
    $scheduler.Connect()
    $folder = $scheduler.GetFolder('\')
    $task = $null
    try { $task = $folder.GetTask($name) }
    catch {
        $cause = $_.Exception
        while ($cause.InnerException) { $cause = $cause.InnerException }
        if ($cause.HResult -ne -2147024894) { throw } # ERROR_FILE_NOT_FOUND
    }
    if ($null -ne $task) {
        $failure = 'Login startup belongs to another configuration or was edited; original preserved'
        $definition = $task.Definition
        $principal = $definition.Principal
        # Task Scheduler may return a local short name instead of the registered SID.
        function Test-CurrentUser([string]$userId) {
            if ($userId -eq $sid) { return $true }
            try {
                $account = [Security.Principal.NTAccount]::new($userId)
                return $account.Translate([Security.Principal.SecurityIdentifier]).Value -eq $sid
            } catch { return $false }
        }
        if ($definition.RegistrationInfo.Source -cne 'clash-shell managed login startup' -or
            $definition.Actions.Count -ne 1 -or $definition.Triggers.Count -ne 1 -or
            -not (Test-CurrentUser $principal.UserId) -or $principal.LogonType -ne 3 -or $principal.RunLevel -ne 0) { throw 'Foreign task' }
        $action = $definition.Actions.Item(1)
        $trigger = $definition.Triggers.Item(1)
        if ($action.Type -ne 0 -or $action.Path -ine $request.executable -or
            $action.Arguments -cne $request.arguments -or $action.WorkingDirectory -ine $request.root -or
            $trigger.Type -ne 9 -or -not (Test-CurrentUser $trigger.UserId) -or -not $trigger.Enabled) { throw 'Foreign task' }
    }
    $failure = 'Cannot change Windows login startup for the current user'
    if ($request.action -eq 'enable' -and $null -eq $task) {
        $definition = $scheduler.NewTask(0)
        $definition.RegistrationInfo.Source = 'clash-shell managed login startup'
        $definition.RegistrationInfo.Description = 'Start the managed core when this user logs in'
        $definition.Principal.UserId = $sid
        $definition.Principal.LogonType = 3 # TASK_LOGON_INTERACTIVE_TOKEN; no password or elevation.
        $definition.Principal.RunLevel = 0
        $definition.Settings.Enabled = $true
        $definition.Settings.Hidden = $true
        $definition.Settings.StartWhenAvailable = $true
        $definition.Settings.DisallowStartIfOnBatteries = $false
        $definition.Settings.StopIfGoingOnBatteries = $false
        $definition.Settings.ExecutionTimeLimit = 'PT0S'
        $definition.Settings.MultipleInstances = 2 # Ignore a second instance of the task.
        $trigger = $definition.Triggers.Create(9) # TASK_TRIGGER_LOGON
        $trigger.UserId = $sid
        $trigger.Enabled = $true
        $action = $definition.Actions.Create(0) # TASK_ACTION_EXEC; arguments are data, not script.
        $action.Path = $request.executable
        $action.Arguments = $request.arguments
        $action.WorkingDirectory = $request.root
        $task = $folder.RegisterTaskDefinition($name, $definition, 2, $sid, $null, 3, $null)
    } elseif ($null -ne $task -and $request.action -ne 'status') {
        # Changing Enabled does not run, stop or unregister the existing instance.
        $task.Enabled = ($request.action -eq 'enable')
    }
    $enabled = $false
    if ($null -ne $task) { $enabled = [bool]$folder.GetTask($name).Enabled }
    [Console]::Write((@{enabled=$enabled; error=$null} | ConvertTo-Json -Compress))
} catch {
    [Console]::Write((@{enabled=$null; error=$failure} | ConvertTo-Json -Compress))
    exit 1
}
