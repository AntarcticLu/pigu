package com.pigu.sdk;

import java.util.Map;

/**
 * Functional callback interface for registering Java methods/lambdas as model-callable Pigu tools.
 */
@FunctionalInterface
public interface PiguToolHandler {
    /**
     * Executes the tool with decoded JSON arguments and returns any JSON-serializable result
     * ({@code Map}, {@code List}, {@code String}, {@code Number}, {@code Boolean}, or {@code null}).
     */
    Object execute(Map<String, Object> input) throws Exception;
}
