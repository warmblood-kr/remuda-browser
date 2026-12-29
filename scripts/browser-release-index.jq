def release_rank:
  ("^(?<major>[0-9]+)\\.(?<minor>[0-9]+)\\.(?<patch>[0-9]+)") as $triple
  | (if $channel == "nightly" then "-nightly\\.(?<time>[0-9]{14})\\.(?<sha>[0-9a-f]{7})" else "" end) as $suffix
  | (capture($triple + $suffix + "$") // error("invalid Browser " + $channel + " version"))
  | [(.major | tonumber), (.minor | tonumber), (.patch | tonumber), .time, .sha];

if .schema != 1 then
  error("unsupported Browser index schema")
elif $channel != "stable" and $channel != "nightly" then
  error("unsupported Browser release channel")
else
  ($version | release_rank) as $rank
  | if any(.[$channel][]?; (.version | release_rank) > $rank) then
      .
    elif any(.[$channel][]?; .version == $version) and .[$channel] != $candidate[0] then
      error("Browser version already identifies different assets")
    else
      .[$channel] = $candidate[0]
    end
end
