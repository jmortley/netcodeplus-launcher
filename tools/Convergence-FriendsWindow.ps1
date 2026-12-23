$ErrorActionPreference = 'Stop'

# The parent owns authentication, presence, game identification, and game handoff.
# Only newline-delimited protocol messages are written to stdout.
function Initialize-FriendsBridge {
    if (-not ('ConvergenceFriendsBridge' -as [type])) {
        Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using System.Threading;
using System.Runtime.InteropServices;
public sealed class ConvergenceFriendsBridge {
    [DllImport("user32.dll", SetLastError=true)] public static extern bool AllowSetForegroundWindow(uint pid);
    private readonly Stream input = new BufferedStream(Console.OpenStandardInput());
    private readonly StreamWriter output = new StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false)) { AutoFlush = true, NewLine = "\n" };
    private readonly Queue<string> messages = new Queue<string>();
    private readonly object gate = new object();
    private void Push(string value) { lock (gate) { if (messages.Count >= 4) { messages.Clear(); messages.Enqueue(null); return; } messages.Enqueue(value); } }
    public ConvergenceFriendsBridge() { var thread = new Thread(ReadLoop); thread.IsBackground = true; thread.Start(); }
    private void ReadLoop() {
        try {
            var bytes = new List<byte>();
            while (true) {
                int b = input.ReadByte();
                if (b < 0) { Push(null); return; }
                if (b == 10) {
                    if (bytes.Count > 0 && bytes[bytes.Count - 1] == 13) bytes.RemoveAt(bytes.Count - 1);
                    Push(new UTF8Encoding(false, true).GetString(bytes.ToArray()));
                    bytes.Clear();
                } else {
                    if (bytes.Count >= 1048576) { Push(null); return; }
                    bytes.Add((byte)b);
                }
            }
        } catch { Push(null); }
    }
    public bool TryRead(out string value) { lock (gate) { if (messages.Count == 0) { value = null; return false; } value = messages.Dequeue(); return true; } }
    public void Send(string value) { output.WriteLine(value); }
}
"@
    }
    $script:friendsBridge = New-Object ConvergenceFriendsBridge
    $script:bridgeNextId = 0
    $script:bridgePending = $null
    $script:bridgeFailed = $false
}

function Stop-FriendsBridge([string]$Message) {
    if ($script:bridgePending -and $script:bridgePending.Operation -ceq 'join') { $Message += ' Registration or input may have completed; check the game before retrying.' }
    $script:bridgeFailed = $true
    $script:bridgePending = $null
    $script:friendsUi.Refresh.Enabled = $false
    $script:friendsUi.Join.Enabled = $false
    $script:friendsUi.Label.Text = $Message
}

function Start-FriendsRequest([string]$Operation, [string]$FriendId = '', [switch]$Automatic) {
    if ($script:bridgeFailed -or $script:bridgePending) { return }
    $script:bridgeNextId++
    $request = [ordered]@{ id = $script:bridgeNextId; op = $Operation }
    if ($Operation -ceq 'join') { $request.friend_id = $FriendId }
    $script:bridgePending = [pscustomobject]@{ Id = $script:bridgeNextId; Operation = $Operation; FriendId = $FriendId; Automatic = [bool]$Automatic; Deadline = [datetime]::UtcNow.AddSeconds(20) }
    $script:friendsUi.Refresh.Enabled = $false
    $script:friendsUi.Join.Enabled = $false
    if (-not $Automatic) { $script:friendsUi.Label.Text = if ($Operation -ceq 'list') { 'Loading friends and presence...' } else { 'Preparing join; keep the game available and release modifier keys...' } }
    try { $script:friendsBridge.Send(($request | ConvertTo-Json -Compress)) }
    catch { Stop-FriendsBridge 'Friends bridge disconnected; close this window and try again.' }
}

function Grant-FriendsForeground {
    $controllerPid = 0
    return ([uint32]::TryParse($env:CONVERGENCE_FRIENDS_CONTROLLER_PID, [ref]$controllerPid) -and $controllerPid -ne 0 -and [ConvergenceFriendsBridge]::AllowSetForegroundWindow($controllerPid))
}

function Update-FriendsSelection {
    $ui = $script:friendsUi
    $ui.Join.Enabled = (-not $script:bridgeFailed -and -not $script:bridgePending -and
        $ui.List.SelectedItems.Count -gt 0 -and $ui.List.SelectedItems[0].Tag.joinable)
}

function Get-ValidatedFriendRows($Result) {
    if ($null -eq $Result -or $null -eq $Result.friends -or $Result.friends -isnot [array] -or $Result.friends.Count -gt 1000) { throw 'Invalid friends list response.' }
    if ($null -ne $Result.warning -and ($Result.warning -isnot [string] -or $Result.warning.Length -gt 500 -or $Result.warning -match '[\x00-\x1f]')) { throw 'Invalid friends warning.' }
    $seen = @{}
    foreach ($friend in $Result.friends) {
        if ($null -eq $friend -or $friend.id -isnot [string] -or $friend.id -cnotmatch '^[0-9a-f]{32}$' -or $seen.ContainsKey($friend.id) -or
            $friend.name -isnot [string] -or $friend.name.Length -lt 1 -or $friend.name.Length -gt 128 -or $friend.name -match '[\x00-\x1f]' -or
            $friend.relationship -cnotin @('Friend', 'Incoming request', 'Outgoing request') -or
            $friend.presence -cnotin @('Online (In Match)', 'Online (Voice Client)', 'Offline', 'Unknown', 'N/A') -or
            $friend.joinable -isnot [bool] -or ($friend.joinable -and ($friend.relationship -cne 'Friend' -or $friend.presence -cne 'Online (In Match)')) -or
            ($friend.relationship -cne 'Friend' -and $friend.presence -cne 'N/A')) { throw 'Invalid friend record.' }
        $seen[$friend.id] = $true
    }
    return ,@($Result.friends)
}

function Receive-FriendsResponse {
    if ($script:bridgeFailed) { return }
    $line = $null
    while ($script:friendsBridge.TryRead([ref]$line)) {
        if ($null -eq $line) { Stop-FriendsBridge 'Friends bridge disconnected; close this window and try again.'; return }
        try {
            if (-not $script:bridgePending -or $line.Length -gt 1048576) { throw 'Unexpected bridge response.' }
            $response = ConvertFrom-Json -InputObject $line -ErrorAction Stop
            if ($null -eq $response -or $response.id -isnot [int] -or $response.id -ne $script:bridgePending.Id -or $response.ok -isnot [bool]) { throw 'Invalid bridge response.' }
            $operation = $script:bridgePending.Operation
            if (-not $response.ok) {
                if ($response.error -isnot [string] -or $response.error.Length -lt 1 -or $response.error.Length -gt 500 -or $response.error -match '[\x00-\x1f]') { throw 'Invalid bridge error.' }
                if ($operation -ceq 'list') {
                    $script:friendsUpdatingRows = $true
                    try { $script:friendsUi.List.Items.Clear() } finally { $script:friendsUpdatingRows = $false }
                }
                $script:friendsUi.Label.Text = "Friends request failed: $($response.error)"
            } elseif ($operation -ceq 'list') {
                $rows = Get-ValidatedFriendRows $response.result
                $selectedId = if ($script:friendsUi.List.SelectedItems.Count -eq 1) { $script:friendsUi.List.SelectedItems[0].Tag.id } else { $null }
                $script:friendsUpdatingRows = $true
                $script:friendsUi.List.BeginUpdate()
                try {
                    $script:friendsUi.List.Items.Clear()
                    foreach ($friend in ($rows | Sort-Object name)) {
                        $item = New-Object Windows.Forms.ListViewItem($friend.name)
                        $null = $item.SubItems.Add($friend.relationship)
                        $null = $item.SubItems.Add($friend.presence)
                        $item.Tag = $friend
                        $null = $script:friendsUi.List.Items.Add($item)
                        if ($friend.id -ceq $selectedId) { $item.Selected = $true }
                    }
                } finally { $script:friendsUi.List.EndUpdate(); $script:friendsUpdatingRows = $false }
                if (-not $script:bridgePending.Automatic) { $script:friendsUi.Label.Text = if ($response.result.warning) { $response.result.warning } elseif ($rows.Count -eq 0) { 'No friends found.' } else { '' } }
            } else {
                if ($response.result.message -isnot [string] -or $response.result.message.Length -lt 1 -or $response.result.message.Length -gt 500 -or $response.result.message -match '[\x00-\x1f]') { throw 'Invalid join response.' }
                if ($response.result.PSObject.Properties.Name -ccontains 'command') { throw 'Invalid join response.' }
                $script:friendsUi.Label.Text = $response.result.message
            }
            $script:bridgePending = $null
            $script:friendsUi.Refresh.Enabled = $true
            Update-FriendsSelection
        } catch { Stop-FriendsBridge 'Invalid friends bridge response; close this window and try again.'; return }
    }
    if ($script:bridgePending -and [datetime]::UtcNow -gt $script:bridgePending.Deadline) {
        Stop-FriendsBridge 'Friends bridge timed out; the action may have completed. Close this window before retrying.'
    }
}

function Get-VoiceFriendsArtworkLocation {
	return 'https://www.gamersonlinux.com/forum/attachments/utfour-13-jpg.24566/'
}

function Update-VoiceFriendsArtwork($Form, $List, $Bottom, $Image) {
	if (-not $Image -or $Form.ClientSize.Width -le 0 -or $Form.ClientSize.Height -le 0 -or
		$List.Width -le 0 -or $List.Height -le 0 -or $Bottom.Width -le 0 -or $Bottom.Height -le 0) { return }
	$canvas = New-Object Drawing.Bitmap($Form.ClientSize.Width, $Form.ClientSize.Height)
	$graphics = [Drawing.Graphics]::FromImage($canvas)
	try {
		$graphics.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
		$graphics.DrawImage($Image, 0, 0, $canvas.Width, $canvas.Height)
		foreach ($control in @($List, $Bottom)) {
			$rect = New-Object Drawing.Rectangle($control.Left, $control.Top, $control.Width, $control.Height)
			$previous = $control.BackgroundImage
			$control.BackgroundImage = $canvas.Clone($rect, $canvas.PixelFormat)
			if ($previous) { $previous.Dispose() }
		}
		$List.Invalidate()
	} finally { $graphics.Dispose(); $canvas.Dispose() }
}

function Show-VoiceFriends([switch]$Overlay) {
	Add-Type -AssemblyName System.Windows.Forms
	Add-Type -AssemblyName System.Drawing
	if (-not ('VoiceFriendsListView' -as [type])) {
		Add-Type -WarningAction SilentlyContinue -ReferencedAssemblies System.Windows.Forms, System.Drawing -TypeDefinition @'
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Windows.Forms;
public class VoiceFriendsListView : ListView {
	public VoiceFriendsListView() { OwnerDraw = true; }
	protected override void OnDrawColumnHeader(DrawListViewColumnHeaderEventArgs e) { e.DrawDefault = true; }
	protected override void OnDrawItem(DrawListViewItemEventArgs e) { if (View != View.Details) e.DrawDefault = true; }
	protected override void OnDrawSubItem(DrawListViewSubItemEventArgs e) {
		if (BackgroundImage == null) { e.DrawDefault = true; return; }
		if (e.Item.Selected && (Focused || !HideSelection)) {
			using (var brush = new SolidBrush(SystemColors.Highlight)) e.Graphics.FillRectangle(brush, e.Bounds);
		} else {
			GraphicsState state = e.Graphics.Save();
			e.Graphics.SetClip(e.Bounds);
			e.Graphics.DrawImageUnscaled(BackgroundImage, 0, 0);
			e.Graphics.Restore(state);
		}
		Rectangle text = e.Bounds;
		text.X += 3; text.Width = System.Math.Max(0, text.Width - 6);
		TextFormatFlags flags = TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine |
			TextFormatFlags.EndEllipsis | TextFormatFlags.NoPrefix | TextFormatFlags.PreserveGraphicsClipping;
		Rectangle shadow = text; shadow.Offset(1, 1);
		TextRenderer.DrawText(e.Graphics, e.SubItem.Text, Font, shadow, Color.Black, flags);
		TextRenderer.DrawText(e.Graphics, e.SubItem.Text, Font, text, Color.White, flags);
		if (e.ColumnIndex == 0 && e.Item.Focused && Focused) e.DrawFocusRectangle(e.Bounds);
	}
}
public class VoiceFriendsButton : Button {
	private bool hovered;
	private bool pressed;
	public VoiceFriendsButton() {
		SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
		FlatStyle = FlatStyle.Flat;
		UseVisualStyleBackColor = false;
	}
	protected override void OnMouseEnter(System.EventArgs e) { hovered = true; Invalidate(); base.OnMouseEnter(e); }
	protected override void OnMouseLeave(System.EventArgs e) { hovered = false; pressed = false; Invalidate(); base.OnMouseLeave(e); }
	protected override void OnMouseDown(MouseEventArgs e) { if (e.Button == MouseButtons.Left) { pressed = true; Invalidate(); } base.OnMouseDown(e); }
	protected override void OnMouseUp(MouseEventArgs e) { pressed = false; Invalidate(); base.OnMouseUp(e); }
	protected override void OnKeyDown(KeyEventArgs e) { if (e.KeyCode == Keys.Space) { pressed = true; Invalidate(); } base.OnKeyDown(e); }
	protected override void OnKeyUp(KeyEventArgs e) { if (e.KeyCode == Keys.Space) { pressed = false; Invalidate(); } base.OnKeyUp(e); }
	protected override void OnEnabledChanged(System.EventArgs e) { pressed = false; Invalidate(); base.OnEnabledChanged(e); }
	protected override void OnGotFocus(System.EventArgs e) { Invalidate(); base.OnGotFocus(e); }
	protected override void OnLostFocus(System.EventArgs e) { pressed = false; Invalidate(); base.OnLostFocus(e); }
	protected override void OnPaint(PaintEventArgs e) {
		bool highContrast = SystemInformation.HighContrast;
		Color fill = highContrast ? SystemColors.Control : !Enabled ? Color.FromArgb(56, 61, 68) :
			pressed ? Color.FromArgb(29, 82, 119) : hovered ? Color.FromArgb(50, 124, 166) : Color.FromArgb(36, 100, 140);
		Color border = highContrast ? SystemColors.ControlText : !Enabled ? Color.FromArgb(120, 127, 135) : Color.FromArgb(137, 200, 230);
		Color text = highContrast ? (Enabled ? SystemColors.ControlText : SystemColors.GrayText) :
			Enabled ? Color.White : Color.FromArgb(200, 205, 210);
		Rectangle rect = ClientRectangle; rect.Width--; rect.Height--;
		using (var brush = new SolidBrush(fill)) e.Graphics.FillRectangle(brush, ClientRectangle);
		using (var pen = new Pen(border)) e.Graphics.DrawRectangle(pen, rect);
		TextRenderer.DrawText(e.Graphics, Text, Font, ClientRectangle, text,
			TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis);
		if (Focused && ShowFocusCues) ControlPaint.DrawFocusRectangle(e.Graphics, Rectangle.Inflate(rect, -4, -4), text, fill);
	}
}
'@
	}
	$form = New-Object Windows.Forms.Form
	$form.Text = 'Convergence Friends List'; $form.ClientSize = New-Object Drawing.Size(620, 420)
	$form.StartPosition = 'CenterScreen'; $form.MinimumSize = New-Object Drawing.Size(480, 320)
	if ($Overlay) {
		$workArea = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
		$form.StartPosition = 'Manual'; $form.Location = New-Object Drawing.Point([Math]::Max(0, $workArea.Right - 640), ($workArea.Top + 20))
	}
	$list = New-Object VoiceFriendsListView
	$list.View = 'Details'; $list.FullRowSelect = $true; $list.MultiSelect = $false; $list.Dock = 'Fill'
	$list.BackColor = [Drawing.Color]::FromArgb(20, 23, 28); $list.ForeColor = [Drawing.Color]::White
	$null = $list.Columns.Add('Name', 220); $null = $list.Columns.Add('Relationship', 190); $null = $list.Columns.Add('Presence', 190)
	$art = New-Object Windows.Forms.PictureBox; $art.Name = 'ArtworkImage'; $art.Visible = $false
	$bottom = New-Object Windows.Forms.Panel; $bottom.Name = 'FriendsActions'; $bottom.Dock = 'Bottom'; $bottom.Height = 140; $bottom.BackColor = [Drawing.Color]::FromArgb(20, 23, 28)
	$refresh = New-Object VoiceFriendsButton; $refresh.Text = 'Refresh'; $refresh.SetBounds(10, 7, 100, 28)
	$join = New-Object VoiceFriendsButton; $join.Text = "Join Friend's Match"; $join.SetBounds(120, 7, 180, 28); $join.Enabled = $false
	$label = New-Object Windows.Forms.Label; $label.Name = 'FriendsStatus'; $label.SetBounds(10, 41, 590, 60); $label.Anchor = 'Left, Right, Top'; $label.ForeColor = [Drawing.Color]::White; $label.BackColor = [Drawing.Color]::Transparent; $label.Text = 'Presence information is not available.'
	$temporary = New-Object Windows.Forms.Label; $temporary.Name = 'TemporaryNotice'; $temporary.SetBounds(10, 108, 590, 30); $temporary.Anchor = 'Left, Right, Top'; $temporary.ForeColor = [Drawing.Color]::White; $temporary.BackColor = [Drawing.Color]::Transparent; $temporary.Text = 'Temporary friends list until master server updates are available again.'
	$artStatus = New-Object Windows.Forms.Label; $artStatus.Name = 'ArtworkStatus'; $artStatus.SetBounds(390, 12, 210, 20); $artStatus.Anchor = 'Top, Right'; $artStatus.TextAlign = 'MiddleRight'; $artStatus.ForeColor = [Drawing.Color]::White; $artStatus.BackColor = [Drawing.Color]::Transparent; $artStatus.Text = 'Loading artwork...'
	$bottom.Controls.Add($refresh); $bottom.Controls.Add($join); $bottom.Controls.Add($label); $bottom.Controls.Add($temporary); $bottom.Controls.Add($artStatus); $form.Controls.Add($list); $form.Controls.Add($bottom); $form.Controls.Add($art)
	$art.Add_LoadCompleted({
		if ($form.IsDisposed -or $form.Disposing) { return }
		if ($_.Error -or $_.Cancelled) { $artStatus.Text = 'Artwork unavailable.' }
		else { Update-VoiceFriendsArtwork $form $list $bottom $art.Image; $artStatus.Visible = $false }
	})
	$form.Add_Resize({ if ($art.Image) { Update-VoiceFriendsArtwork $form $list $bottom $art.Image } })


    Initialize-FriendsBridge
    $script:friendsUi = @{ Form = $form; List = $list; Refresh = $refresh; Join = $join; Label = $label }
    $list.Add_SelectedIndexChanged({
        Update-FriendsSelection
    })
    $joinMatch = {
        if ($join.Enabled -and $list.SelectedItems.Count -eq 1) {
            if (-not (Grant-FriendsForeground)) { $label.Text = 'Cannot grant game focus to launcher; activate this window and try again.'; return }
            Start-FriendsRequest 'join' $list.SelectedItems[0].Tag.id
        }
    }
    $list.Add_DoubleClick({ & $joinMatch })
    $list.Add_KeyDown({ if ($_.KeyCode -eq [Windows.Forms.Keys]::Enter) { $_.Handled = $true; & $joinMatch } })
    $join.Add_Click({ & $joinMatch })
    $refresh.Add_Click({ Start-FriendsRequest 'list' })
    $timer = New-Object Windows.Forms.Timer; $timer.Interval = 30000
    $timer.Add_Tick({ Start-FriendsRequest 'list' -Automatic })
    $bridgeTimer = New-Object Windows.Forms.Timer; $bridgeTimer.Interval = 100
    $bridgeTimer.Add_Tick({ Receive-FriendsResponse })
    $form.Add_Shown({
        try { $art.LoadAsync((Get-VoiceFriendsArtworkLocation)) }
        catch { $artStatus.Text = 'Artwork unavailable.' }
        Start-FriendsRequest 'list'
        $bridgeTimer.Start(); $timer.Start()
    })
    try { $null = $form.ShowDialog() } finally {
        $bridgeTimer.Stop(); $bridgeTimer.Dispose(); $timer.Stop(); $timer.Dispose(); $art.CancelAsync()
        if ($art.Image) { $art.Image.Dispose() }
        if ($list.BackgroundImage) { $list.BackgroundImage.Dispose() }
        if ($bottom.BackgroundImage) { $bottom.BackgroundImage.Dispose() }
        $form.Dispose()
    }
}

if ($MyInvocation.InvocationName -ne '.') {
    try { Show-VoiceFriends -Overlay }
    catch {
        [Console]::Error.WriteLine('Could not start Convergence Friends List: ' + $_.Exception.Message)
        try {
            Add-Type -AssemblyName System.Windows.Forms
            $null = [Windows.Forms.MessageBox]::Show('Could not start Convergence Friends List. See launcher diagnostics.', 'Convergence Friends List', 'OK', 'Error')
        } catch { }
        exit 1
    }
}
