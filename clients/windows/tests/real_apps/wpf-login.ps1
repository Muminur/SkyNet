# The WPF window of tests/real_apps/mod.rs. The password is made up. Its
# length and how the window shows it are in the title, for the test to read.
# "Show or hide" does what such windows do: a text box with the same text
# takes the place of the password box, and keeps the text when it is hidden.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationFramework
$xaml = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        Title="SkyNet test login: starting" Left="120" Top="120" Width="440" Height="260">
  <StackPanel Margin="12">
    <TextBox x:Name="User" AutomationProperties.Name="User name" Text="someone" Margin="0,0,0,8"/>
    <PasswordBox x:Name="Secret" AutomationProperties.Name="Secret word" Margin="0,0,0,8"/>
    <TextBox x:Name="Shown" AutomationProperties.Name="Secret word" Visibility="Collapsed" Margin="0,0,0,8"/>
    <Button x:Name="Show" Content="Show or hide"/>
  </StackPanel>
</Window>
'@
$window = [Windows.Markup.XamlReader]::Parse($xaml)
$secret = $window.FindName('Secret')
$shown = $window.FindName('Shown')
$tell = {
    $title = if ($shown.Visibility -eq 'Visible') { "text $($shown.Text.Length)" } else { "password $($secret.Password.Length)" }
    $window.Title = "SkyNet test login: $title"
}
$secret.Password = 's3cret-wpf'
$secret.Add_PasswordChanged($tell)
$shown.Add_TextChanged($tell)
$window.FindName('Show').Add_Click({
    if ($shown.Visibility -eq 'Visible') {
        $secret.Password = $shown.Text
        $shown.Visibility = 'Collapsed'
        $secret.Visibility = 'Visible'
    } else {
        $shown.Text = $secret.Password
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
