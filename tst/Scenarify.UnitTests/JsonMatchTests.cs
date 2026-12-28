namespace Scenarify.UnitTests;

[Trait("TestType", "UnitTest")]
public class JsonMatchTests
{
    [Theory]
    [InlineData("\"Not enough funds in wallet\"", true)]
    [InlineData("\"not enough funds\"", false)]
    [InlineData("3", false)]
    public void contains_matcher_checks_substrings(string actual, bool ok)
    {
        var expected = new ScenarioVariables().ExpandJson($$"""{ "detail": "{{Json.Contains("Not enough funds")}}", "amount": "{{Json.Absent}}" }""");
        Assert.Equal(ok, JsonMatch.IsMatch(expected, JsonNode.Parse($$"""{ "detail": {{actual}} }""")));
    }

    [Fact]
    public void failure_message_lists_differences_then_actual_body()
    {
        var ex = Assert.Throws<JsonMatchException>(() =>
            JsonMatch.AssertMatches(Json.Inline("""{ "status": "Settled" }"""), """{ "status": "Accepted", "id": 7 }"""));
        Assert.Contains("1 difference", ex.Message);
        Assert.Contains("$.status: expected \"Settled\", actual \"Accepted\"", ex.Message);
        Assert.Contains("Actual:", ex.Message);
        Assert.Contains("\"id\": 7", ex.Message);
    }

    [Fact]
    public void non_json_actual_shows_the_text()
    {
        var ex = Assert.Throws<JsonMatchException>(() => JsonMatch.AssertMatches(Json.Inline("{}"), "<html>oops</html>"));
        Assert.Contains("<html>oops</html>", ex.Message);
    }

    [Fact]
    public void assert_matches_expands_variables()
    {
        var vars = new ScenarioVariables("sbx", "cust-12345678").Set("stake", 10);
        JsonMatch.AssertMatches(Json.Inline("""{ "customerId": "{{customerId}}", "stake": "{{stake}}" }"""),
            """{ "customerId": "cust-12345678", "stake": 10.00 }""", variables: vars);
    }
}
