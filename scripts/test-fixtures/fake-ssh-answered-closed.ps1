# Reads the first request's 3-byte head, which ends in its message id, and
# writes the 30-byte nvim_get_api_info reply for that id: channel 1, API
# version 0.12.
$in = [Console]::OpenStandardInput()
$head = New-Object byte[] 3
$read = 0
while ($read -lt 3) {
  $got = $in.Read($head, $read, 3 - $read)
  if ($got -le 0) { exit 255 }
  $read += $got
}
$out = [Console]::OpenStandardOutput()
$ascii = [Text.Encoding]::ASCII
$reply = [byte[]](0x94, 0x01, $head[2], 0xC0, 0x92, 0x01, 0x81, 0xA7) + $ascii.GetBytes('version') + [byte[]](0x82, 0xA5) + $ascii.GetBytes('major') + [byte[]](0x00, 0xA5) + $ascii.GetBytes('minor') + [byte[]](0x0C)
$out.Write($reply, 0, $reply.Length)
$out.Flush()
exit 255
