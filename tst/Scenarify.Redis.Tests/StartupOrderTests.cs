using System.Net;

namespace XUnitRedisTests;

[Collection(ContainerCollection.Name)]
[Trait("TestType", "ServiceTest")]
public class StartupOrderTests(Containers containers)
{
    [Fact]
    public async Task mock_server_files_load_only_after_features_have_started()
    {
        var url = $"{containers.MockUrl}/startup-order";
        var probe = new MockProbeFeature(url);
        await using var fixture = new StartupOrderFixture(containers.MockUrl, probe);

        await fixture.InitializeAsync();

        Assert.Equal(HttpStatusCode.NotFound, probe.StatusAtStart);
        using var http = new HttpClient();
        using var response = await http.GetAsync(url, TestContext.Current.CancellationToken);
        Assert.Equal(HttpStatusCode.OK, response.StatusCode);
    }
}
