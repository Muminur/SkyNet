# The WPF window of tests/real_apps/mod.rs. The password is made up. Its
# length and how the window shows it are in the title, for the test to read.
# As in many such windows, a text box that is bound to the same text takes the
# place of the password box for "show", so it has the password all the time:
# here once collapsed (no size) and once hidden (its size kept). A hidden
# label has it too.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationFramework
$xaml = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        Title="SkyNet test login: starting" Left="120" Top="120" Width="440" Height="320">
  <StackPanel Margin="12">
    <TextBox x:Name="User" AutomationProperties.Name="User name" Text="someone" Margin="0,0,0,8"/>
    <PasswordBox x:Name="Secret" AutomationProperties.Name="Secret word" Margin="0,0,0,8"/>
    <TextBox x:Name="Shown" AutomationProperties.Name="Secret word" Visibility="Collapsed" Margin="0,0,0,8"/>
    <TextBox x:Name="Kept" AutomationProperties.Name="Secret word" Visibility="Hidden" Margin="0,0,0,8"/>
    <TextBlock x:Name="Label" Visibility="Hidden" Margin="0,0,0,8"/>
    <Button x:Name="Show" Content="Show or hide"/>
  </StackPanel>
</Window>
'@
$window = [Windows.Markup.XamlReader]::Parse($xaml)
$secret = $window.FindName('Secret')
$shown = $window.FindName('Shown')
$kept = $window.FindName('Kept')
$label = $window.FindName('Label')
$tell = {
    $title = if ($shown.Visibility -eq 'Visible') { "text $($shown.Text.Length)" } else { "password $($secret.Password.Length)" }
    $window.Title = "SkyNet test login: $title"
}
# Each follows the other, and stops where nothing changes any more.
$secret.Add_PasswordChanged({
    if ($shown.Text -cne $secret.Password) { $shown.Text = $secret.Password }
    $kept.Text = $label.Text = $secret.Password
    & $tell
})
$shown.Add_TextChanged({
    if ($secret.Password -cne $shown.Text) { $secret.Password = $shown.Text }
    & $tell
})
$secret.Password = 's3cret-wpf'
$window.FindName('Show').Add_Click({
    if ($shown.Visibility -eq 'Visible') {
        $shown.Visibility = 'Collapsed'
        $secret.Visibility = 'Visible'
    } else {
        $secret.Visibility = 'Collapsed'
        $shown.Visibility = 'Visible'
    }
    & $tell
})
$window.Add_ContentRendered({
    $null = $window.Activate()
    $null = $secret.Focus()
    & $tell
})
# It ends by itself too, should the test be gone.
$timer = New-Object Windows.Threading.DispatcherTimer
$timer.Interval = [TimeSpan]::FromSeconds(120)
$timer.Add_Tick({ $window.Close() })
$timer.Start()
$null = $window.ShowDialog()
