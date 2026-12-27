package com.pigu.sdk;

/**
 * Raised when {@code pigu rpc} returns a JSON-RPC 2.0 error object.
 */
public final class PiguRpcError extends RuntimeException {
    private static final long serialVersionUID = 1L;
    private final int code;

    public PiguRpcError(int code, String message) {
        super(message);
        this.code = code;
    }

    public int code() {
        return code;
    }
}
