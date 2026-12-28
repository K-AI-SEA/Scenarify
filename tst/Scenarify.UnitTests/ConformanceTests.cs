using System.Text.Json;
using System.Text.Json.Serialization;

namespace Scenarify.UnitTests;

/// <summary>Runs the language-neutral cases in <c>conformance/</c>; see the README there for the format.</summary>
[Trait("TestType", "UnitTest")]
public class ConformanceTests
{
    private static readonly JsonSerializerOptions CaseOptions = new(JsonSerializerDefaults.Web)
    {
        UnmappedMemberHandling = JsonUnmappedMemberHandling.Disallow,
    };

    private static readonly Dictionary<string, MatchCase> MatchCases = Load<MatchCase>("match.json");
    private static readonly Dictionary<string, ExpandCase> ExpandCases = Load<ExpandCase>("expand.json");
    private static readonly Dictionary<string, PathCase> PathCases = Load<PathCase>("paths.json");
    private static readonly Dictionary<string, PatchCase> PatchCases = Load<PatchCase>("patch.json");

    public static TheoryData<string> MatchNames => new(MatchCases.Keys);
    public static TheoryData<string> ExpandNames => new(ExpandCases.Keys);
    public static TheoryData<string> PathNames => new(PathCases.Keys);
    public static TheoryData<string> PatchNames => new(PatchCases.Keys);

    [Theory]
    [MemberData(nameof(MatchNames))]
    public void match(string name)
    {
        var c = MatchCases[name];
        var options = new JsonMatchOptions
        {
            Exact = c.Options?.Exact ?? false,
            UnorderedArrays = c.Options?.UnorderedArrays ?? false,
            Ignoring = c.Options?.Ignoring ?? [],
        };
        if (ExpectsError(c, () => JsonMatch.Compare(c.Expected, c.Actual, options)))
            return;

        Assert.NotNull(c.Mismatches);
        var found = JsonMatch.Compare(c.Expected, c.Actual, options);
        Assert.Equal(c.Mismatches.Select(m => m.Path), found.Select(m => m.Path));
        foreach (var (wanted, actual) in c.Mismatches.Zip(found))
        {
            if (wanted.Expected is not null)
                Assert.Equal(wanted.Expected, actual.Expected);
            if (wanted.Actual is not null)
                Assert.Equal(wanted.Actual, actual.Actual);
        }
    }

    [Theory]
    [MemberData(nameof(ExpandNames))]
    public void expand(string name)
    {
        var c = ExpandCases[name];
        Assert.True(c.Json is null != c.Text is null, "A case has either json or text.");
        Check(c, () => c.Json is not null ? Variables(c).ExpandJson(c.Json) : JsonValue.Create(Variables(c).ExpandText(c.Text!)));
    }

    [Theory]
    [MemberData(nameof(PathNames))]
    public void path(string name)
    {
        var c = PathCases[name];
        Check(c, () =>
        {
            switch (c.Operation)
            {
                case "single":
                    return JsonPaths.SelectSingle(c.Root, Assert.Single(c.Paths));
                case "select":
                    return new JsonArray(JsonPaths.Select(c.Root, Assert.Single(c.Paths))
                        .Select(hit => (JsonNode)new JsonObject { ["path"] = hit.Path, ["value"] = hit.Node?.DeepClone() }).ToArray());
                case "project":
                    return JsonPaths.Project(c.Root, c.Paths);
                case "remove":
                    var copy = c.Root?.DeepClone();
                    JsonPaths.Remove(copy, Assert.Single(c.Paths));
                    return copy;
                default:
                    throw new NotSupportedException($"Unknown operation in case '{name}'.");
            }
        });
    }

    [Theory]
    [MemberData(nameof(PatchNames))]
    public void patch(string name)
    {
        var c = PatchCases[name];
        Check(c, () => Json.Patch(Json.Inline(c.Target), Json.Inline(c.Patch)).Resolve(Variables(c)));
    }

    private static void Check(ResultCase c, Func<JsonNode?> run)
    {
        if (ExpectsError(c, () => run()))
            return;
        var actual = run();
        Assert.True(JsonNode.DeepEquals(c.Result, actual),
            $"Expected {c.Result?.ToJsonString() ?? "null"}{Environment.NewLine}Actual   {actual?.ToJsonString() ?? "null"}");
    }

    private static bool ExpectsError(Case c, Action run)
    {
        if (c.ErrorContains is null)
            return false;
        var error = Assert.ThrowsAny<Exception>(run);
        Assert.All(c.ErrorContains, text => Assert.Contains(text, error.Message));
        return true;
    }

    private static ScenarioVariables Variables(TokenCase c)
    {
        var variables = new ScenarioVariables("sbx", "c1", new DateTimeOffset(2026, 9, 15, 10, 0, 0, TimeSpan.Zero));
        foreach (var (key, value) in c.Variables ?? [])
            variables.Set(key, value);
        foreach (var (key, json) in c.Sources ?? [])
            variables.Set(key, Json.Inline(json));
        return c.Locals is null
            ? variables
            : variables.WithLocals(c.Locals.Select(kv => new KeyValuePair<string, object?>(kv.Key, kv.Value)));
    }

    private static Dictionary<string, T> Load<T>(string file) where T : Case
    {
        var path = Path.Combine(AppContext.BaseDirectory, "conformance", file);
        var cases = JsonSerializer.Deserialize<List<T>>(File.ReadAllText(path), CaseOptions)!;
        if (cases.Count == 0)
            throw new InvalidOperationException($"{file} has no cases.");
        return cases.ToDictionary(c => c.Name);
    }

    private abstract record Case
    {
        public required string Name { get; init; }
        public string[]? ErrorContains { get; init; }
    }

    private abstract record ResultCase : TokenCase
    {
        public JsonNode? Result { get; init; }
    }

    private abstract record TokenCase : Case
    {
        public Dictionary<string, JsonNode?>? Variables { get; init; }
        public Dictionary<string, string>? Sources { get; init; }
        public Dictionary<string, JsonNode?>? Locals { get; init; }
    }

    private sealed record MatchCase : Case
    {
        public required JsonNode? Expected { get; init; }
        public required JsonNode? Actual { get; init; }
        public MatchOptions? Options { get; init; }
        public Mismatch[]? Mismatches { get; init; }
    }

    private sealed record MatchOptions(bool Exact = false, bool UnorderedArrays = false, string[]? Ignoring = null);

    private sealed record Mismatch(string Path, string? Expected = null, string? Actual = null);

    private sealed record ExpandCase : ResultCase
    {
        public string? Json { get; init; }
        public string? Text { get; init; }
    }

    private sealed record PathCase : ResultCase
    {
        public required string Operation { get; init; }
        public required JsonNode? Root { get; init; }
        public required string[] Paths { get; init; }
    }

    private sealed record PatchCase : ResultCase
    {
        public required string Target { get; init; }
        public required string Patch { get; init; }
    }
}
