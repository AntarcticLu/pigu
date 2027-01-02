import com.pigu.sdk.Pigu;
import com.pigu.sdk.PiguClient;
import com.pigu.sdk.PiguJson;
import com.pigu.sdk.PiguSpawnOptions;

import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.Map;

/**
 * Enterprise multi-tenant Agent starter built on zero-dependency Java 17+ {@code pigu-sdk}.
 *
 * <p>Demonstrates:
 * <ul>
 *   <li>{@code toolProfile("chat")} host sandbox (disables bash / fs / native CLI tools)</li>
 *   <li>{@code namespace("dept_finance")} multi-tenant session &amp; memory isolation</li>
 *   <li>Java lambda callback tool ({@code lookup_budget})</li>
 *   <li>{@code beforePrompt} &amp; {@code afterTurn} audit hooks + token usage reporting</li>
 * </ul>
 */
public final class EnterpriseAgentDemo {
    private static final Map<String, Map<String, Object>> BUDGETS = Map.of(
            "Q4-CLOUD", Map.of("remainingUsd", 42_500, "owner", "SRE", "status", "approved"),
            "Q4-TRAVEL", Map.of("remainingUsd", 3_200, "owner", "Ops", "status", "review")
    );

    public static void main(String[] args) throws Exception {
        Path tempData = Files.createTempDirectory("pigu-enterprise-java-");
        PiguSpawnOptions opts = PiguSpawnOptions.defaults()
                .dataDir(tempData.toString())
                .toolProfile("chat")
                .namespace("dept_finance")
                .autoApprove(true)
                .beforePrompt((sessionId, payload) -> {
                    System.out.println("[audit:beforePrompt] session=" + sessionId);
                    return payload;
                })
                .afterTurn(result -> System.out.println(
                        "[audit:afterTurn] outcome=" + result.get("outcome")
                                + " usage=" + PiguJson.stringify(result.get("usage"))));

        try (PiguClient client = Pigu.spawn(opts)) {
            client.tools().register(
                    "lookup_budget",
                    "Look up remaining departmental budget by budget code (e.g. Q4-CLOUD).",
                    PiguJson.obj(
                            "type", "object",
                            "properties", PiguJson.obj("code", PiguJson.obj("type", "string")),
                            "required", List.of("code")),
                    input -> {
                        String code = PiguJson.asString(input.get("code")).toUpperCase();
                        return BUDGETS.getOrDefault(code, Map.of("error", "Unknown budget code: " + code));
                    });

            client.memory().upsert(PiguJson.obj(
                    "scope", "global",
                    "namespace", "dept_finance",
                    "title", "Approval Threshold",
                    "content", "Expenses above $10,000 require CFO sign-off."));

            Map<String, Object> createInput = PiguJson.obj(
                    "namespace", "dept_finance",
                    "toolProfile", "chat",
                    "system", "You are a finance approval assistant. Always call lookup_budget first.");
            String envModel = System.getenv("PIGU_MODEL");
            if (envModel != null && envModel.contains("/")) {
                int idx = envModel.indexOf('/');
                createInput.put("model", PiguJson.obj(
                        "providerID", envModel.substring(0, idx),
                        "id", envModel.substring(idx + 1)));
            }
            Map<String, Object> session = client.sessions().create(createInput);
            String sessionId = PiguJson.asString(session.get("id"));

            if ("1".equals(System.getenv("DRY_RUN"))) {
                System.out.println("DRY_RUN_OK session=" + sessionId + " namespace=" + session.get("namespace"));
                return;
            }

            Map<String, Object> reply = client.sessions().ask(
                    sessionId,
                    "Can we approve an $8,000 spend under budget Q4-CLOUD?");
            System.out.println("=== Reply ===");
            System.out.println(reply.get("text"));
        }
    }
}
