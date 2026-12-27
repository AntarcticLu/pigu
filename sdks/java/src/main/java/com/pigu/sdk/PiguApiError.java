package com.pigu.sdk;

/**
 * Raised when the Pigu HTTP server returns a non-2xx status code.
 */
public final class PiguApiError extends RuntimeException {
    private static final long serialVersionUID = 1L;
    private final int status;
    private final transient Object body;

    public PiguApiError(int status, String message, Object body) {
        super(message);
        this.status = status;
        this.body = body;
    }

    public int status() {
        return status;
    }

    public Object body() {
        return body;
    }
}
