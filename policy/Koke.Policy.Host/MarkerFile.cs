// SPDX-License-Identifier: GPL-3.0-or-later
using System.Globalization;
using System.Text;

namespace Koke.Policy.Host;

/// <summary>One durable write of the markers: the file at <paramref name="Path"/> (under the markers' directory) gets <paramref name="Text"/>.</summary>
readonly record struct MarkerWrite(string Path, string Text);

/// <summary>
/// The markers' form on the disk: one file, <c>state</c>, of lines <c>running</c>, <c>pending</c>,
/// <c>compiling</c> and <c>last-good</c> with a hash, <c>quarantined</c> with a hash, and <c>crashes</c> with a hash
/// and a count, beside the last good source's copy (<c>last-good/&lt;hash&gt;/</c>). A change of
/// state is one write of the whole file, durable on its own (written, flushed, renamed into
/// place, and the directory flushed), so that a host that ends in the middle of one leaves the
/// state before it or the state after it, never a mix of the two (C5-05).
/// </summary>
static class MarkerFile
{
    const string StateFile = "state", LastGoodDir = "last-good";
    const string Running = "running", Pending = "pending", Compiling = "compiling", LastGood = "last-good", Quarantined = "quarantined", Crashes = "crashes";

    /// <summary>
    /// What the markers in <paramref name="dir"/> say: nothing when there is no state yet. A line
    /// that is not one of the markers, or names no hash, says nothing.
    /// </summary>
    /// <exception cref="IOException">The state cannot be read.</exception>
    /// <exception cref="UnauthorizedAccessException">The state cannot be read.</exception>
    public static MarkerState Read(string dir)
    {
        var path = Path.Combine(dir, StateFile);
        var state = new MarkerState();
        if (!File.Exists(path)) return state;
        foreach (var line in File.ReadAllLines(path))
        {
            var words = line.Split(' ', StringSplitOptions.RemoveEmptyEntries);
            if (words.Length < 2 || !IsHash(words[1])) continue;
            var hash = words[1];
            state = (words[0], words.Length) switch
            {
                (Running, 2) => state with { Running = hash },
                (Pending, 2) => state with { Pending = hash },
                (Compiling, 2) => state with { Compiling = hash },
                (LastGood, 2) => state with { LastGood = hash },
                (Quarantined, 2) => state with { Quarantined = state.Quarantined.Add(hash) },
                (Crashes, 3) when int.TryParse(words[2], NumberStyles.None, CultureInfo.InvariantCulture, out int n) && n > 0 =>
                    state with { Crashes = state.Crashes.SetItem(hash, n) },
                _ => state,
            };
        }
        return state;
    }

    /// <summary>The writes, in order, that change what the markers say from <paramref name="before"/> to <paramref name="after"/>: none, or the whole state at once.</summary>
    public static IReadOnlyList<MarkerWrite> Writes(MarkerState before, MarkerState after)
    {
        var text = Text(after);
        return text == Text(before) ? [] : [new(StateFile, text)];
    }

    /// <summary>Where the copy of the last good source <paramref name="hash"/> is kept under <paramref name="dir"/>.</summary>
    public static string LastGoodCopy(string dir, string hash) => Path.Combine(dir, LastGoodDir, hash);

    /// <summary>Writes <paramref name="text"/> into <paramref name="path"/> so that it has either its old content or all of the new.</summary>
    public static void WriteDurably(string path, string text)
    {
        var temporary = path + ".tmp";
        using (var stream = new FileStream(temporary, FileMode.Create, FileAccess.Write, FileShare.None))
        {
            stream.Write(Encoding.UTF8.GetBytes(text));
            stream.Flush(flushToDisk: true);
        }
        File.Move(temporary, path, overwrite: true);
        Native.SyncDirectory(Path.GetDirectoryName(path)!);
    }

    static string Text(MarkerState s)
    {
        var text = new StringBuilder();
        if (s.Running is { } running) text.Append($"{Running} {running}\n");
        if (s.Pending is { } pending) text.Append($"{Pending} {pending}\n");
        if (s.Compiling is { } compiling) text.Append($"{Compiling} {compiling}\n");
        if (s.LastGood is { } lastGood) text.Append($"{LastGood} {lastGood}\n");
        foreach (var hash in s.Quarantined.Order(StringComparer.Ordinal)) text.Append($"{Quarantined} {hash}\n");
        foreach (var (hash, count) in s.Crashes.OrderBy(c => c.Key, StringComparer.Ordinal))
            text.Append(CultureInfo.InvariantCulture, $"{Crashes} {hash} {count}\n");
        return text.ToString();
    }

    static bool IsHash(string text) =>
        text == Generation.Builtin || (text.Length == 64 && text.All(c => char.IsAsciiHexDigitLower(c) || char.IsAsciiDigit(c)));
}
