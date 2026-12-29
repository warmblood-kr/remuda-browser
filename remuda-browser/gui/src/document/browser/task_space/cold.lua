return {
  api = "remuda-module-v1",
  state_version = 1,
  initialize = function() return {} end,
  start = function()
    remuda.cold_started = true
    error("unexpected start")
  end,
  commands = function()
    remuda.cold_reads = 0
    remuda.extension_command("butler", function(args)
      assert(args[1] == "task" and args[2] == "browse")
      if args[3] == "01ARZ3NDEKTSV4RRFFQ69G5FAX" then error("permission denied") end
      remuda.cold_reads = remuda.cold_reads + 1
      if args[3] then
        assert(args[3] == "01ARZ3NDEKTSV4RRFFQ69G5FAW")
        return [[{"id":"01ARZ3NDEKTSV4RRFFQ69G5FAW","title":"Release","state":"open",
          "roles":[],"files":[],"journal":{"ticket":"next","entries":[],"decisions":[
            {"ticket":"chosen","entry":"first","body":"Release Friday","reason":"Approved time"}
          ]}}]]
      end
      return '{"tasks":[{"id":"01ARZ3NDEKTSV4RRFFQ69G5FAW","title":"Release","chosen":true}]}'
    end)
  end,
}
