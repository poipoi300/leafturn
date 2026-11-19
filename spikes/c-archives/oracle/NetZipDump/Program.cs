// Reads ZIP fixtures with System.IO.Compression.ZipArchive, the reader NeeView 46.3 uses
// (NeeView/Archiver/ZipArchive.cs), and prints what it reports as JSON.
//
//   dotnet run -c Release -- <fixtures-dir>
//
// NeeView opens entries with an explicit name encoding chosen by its ZIP "Encoding" setting;
// this tool shows the three settings that matter on a Japanese system: UTF-8 (null encoding),
// and Windows-31J (code page 932, what `Local` means there). `Auto` is NeeView's own rule
// (UTF-8 only if every unflagged name is valid UTF-8, else the local encoding); it is
// reproduced here from ZipAnalyzer.cs so the output can be compared with the Rust provider.
using System.Diagnostics;
using System.IO.Compression;
using System.Text;
using System.Text.Json;

Encoding.RegisterProvider(CodePagesEncodingProvider.Instance);

if (args.Length != 1)
{
    Console.Error.WriteLine("usage: NetZipDump <fixtures-dir>");
    return 2;
}

var dir = args[0];
var shiftJis = Encoding.GetEncoding(932);
var report = new Dictionary<string, object?>
{
    ["runtime"] = System.Runtime.InteropServices.RuntimeInformation.FrameworkDescription,
};

foreach (var id in new[] { "names-sjis", "names-utf8", "names-mixed", "names-duplicates", "zip-cd-reordered" })
{
    var path = Path.Combine(dir, id + ".zip");
    var perEncoding = new Dictionary<string, object?>();
    foreach (var (label, encoding) in new (string, Encoding?)[] { ("utf8", null), ("cp932", shiftJis), ("auto", AutoEncoding(path, shiftJis)) })
    {
        using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read);
        using var archive = new ZipArchive(stream, ZipArchiveMode.Read, false, encoding);
        perEncoding[label] = archive.Entries
            .Select((entry, ordinal) => new
            {
                ordinal,
                fullName = entry.FullName,
                length = entry.Length,
                isDirectory = entry.Name == "" && entry.FullName.Length > 0 && (entry.FullName[^1] == '/' || entry.FullName[^1] == '\\'),
            })
            .ToArray();
    }
    report[id] = perEncoding;
}

// Duplicate handling as NeeView's FindEntry sees it: GetEntry returns the first entry of that name.
{
    using var stream = new FileStream(Path.Combine(dir, "names-duplicates.zip"), FileMode.Open, FileAccess.Read, FileShare.Read);
    using var archive = new ZipArchive(stream, ZipArchiveMode.Read, false, null);
    var first = archive.GetEntry("page.png");
    using var reader = new StreamReader(first!.Open());
    report["duplicates_get_entry_first_body"] = reader.ReadToEnd();
}

// Index cost of the same fixtures that the Rust backends were measured on.
var costs = new Dictionary<string, object?>();
foreach (var id in new[] { "zip-10k", "zip-1m", "zip-4gib-offsets" })
{
    var path = Path.Combine(dir, id + ".zip");
    var samples = new List<double>();
    long heapGrowth = 0;
    int count = 0;
    for (var run = 0; run < 5; run++)
    {
        GC.Collect();
        GC.WaitForPendingFinalizers();
        var before = GC.GetTotalMemory(true);
        var clock = Stopwatch.StartNew();
        using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read);
        using var archive = new ZipArchive(stream, ZipArchiveMode.Read, false, null);
        count = archive.Entries.Count;
        clock.Stop();
        heapGrowth = GC.GetTotalMemory(false) - before;
        samples.Add(clock.Elapsed.TotalMilliseconds);
    }
    samples.Sort();
    costs[id] = new { entries = count, open_ms_median = samples[samples.Count / 2], open_ms_all = samples, managed_heap_growth_bytes = heapGrowth };
}
report["index_cost"] = costs;

// What a page turn costs when every open re-reads the directory, as NeeView's ZipFile.Open does per member.
{
    var path = Path.Combine(dir, "zip-1m.zip");
    var clock = Stopwatch.StartNew();
    using var archive = ZipFile.Open(path, ZipArchiveMode.Read);
    var entry = archive.Entries[500_000];
    using var stream = entry.Open();
    clock.Stop();
    report["open_one_member_of_1m_ms"] = clock.Elapsed.TotalMilliseconds;
}

Console.WriteLine(JsonSerializer.Serialize(report, new JsonSerializerOptions { WriteIndented = true, Encoder = System.Text.Encodings.Web.JavaScriptEncoder.UnsafeRelaxedJsonEscaping }));
return 0;

// NeeView ZipArchive.GetEncoding with ZipEncoding.Auto: UTF-8 when ZipAnalyzer finds every
// unflagged central-directory name to be (loosely) valid UTF-8, otherwise the local encoding.
static Encoding? AutoEncoding(string path, Encoding local)
{
    using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read);
    var bytes = new byte[stream.Length];
    stream.ReadExactly(bytes);
    var eocd = bytes.AsSpan().LastIndexOf(new byte[] { 0x50, 0x4B, 0x05, 0x06 });
    var count = BitConverter.ToUInt16(bytes, eocd + 10);
    var position = (int)BitConverter.ToUInt32(bytes, eocd + 16);
    for (var i = 0; i < count; i++)
    {
        var flags = BitConverter.ToUInt16(bytes, position + 8);
        var nameLength = BitConverter.ToUInt16(bytes, position + 28);
        var extraLength = BitConverter.ToUInt16(bytes, position + 30);
        var commentLength = BitConverter.ToUInt16(bytes, position + 32);
        if ((flags & 0x0800) == 0 && !LooksLikeUtf8(bytes.AsSpan(position + 46, nameLength)))
        {
            return local;
        }
        position += 46 + nameLength + extraLength + commentLength;
    }
    return null;
}

// NeeView ZipAnalyzer.IsUTF8Binary, ported without change of meaning.
static bool LooksLikeUtf8(ReadOnlySpan<byte> bytes)
{
    var pending = 0;
    foreach (var b in bytes)
    {
        if (pending > 0)
        {
            if ((b & 0b1100_0000) != 0b1000_0000) return false;
            pending--;
        }
        else if ((b & 0b1000_0000) == 0) pending = 0;
        else if ((b & 0b1110_0000) == 0b1100_0000) pending = 1;
        else if ((b & 0b1111_0000) == 0b1110_0000) pending = 2;
        else if ((b & 0b1111_1000) == 0b1111_0000) pending = 3;
        else return false;
    }
    return true;
}
