// SPDX-License-Identifier: GPL-3.0-or-later
// The child of StdioTests: an agent whose standard streams are its connection.
using Koke.Agent;
using Koke.Agent.Tests;

if (args is not ["stdio" or "joint"])
{
    return 2;
}

await using (var agent = await KokeAgent.ConnectAsync(AgentEndpoint.Stdio()))
{
    if (args[0] == "joint")
    {
        try
        {
            await agent.RequestScreenAndInputAsync(AgentTarget.Desktop);
            return 3;
        }
        catch (AgentException e) when (e.Code == AgentErrorCode.ProtocolError)
        {
            await Expect.FailureAsync(AgentErrorCode.ConnectionClosed, agent.GetStatusAsync());
        }
    }

    Console.WriteLine("noise");
}

await Task.Delay(TimeSpan.FromMinutes(1));
return 0;
