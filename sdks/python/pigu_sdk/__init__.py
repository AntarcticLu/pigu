"""Zero-dependency Python SDK for the pure-Rust Pigu AI workspace kernel."""

from .binary import attachment_from_file, ensure_pigu_binary, resolve_pigu_binary
from .client import Pigu, PiguApiError, PiguClient
from .rpc import PiguRpc, PiguRpcError

__all__ = [
    "Pigu",
    "PiguApiError",
    "PiguClient",
    "PiguRpc",
    "PiguRpcError",
    "attachment_from_file",
    "ensure_pigu_binary",
    "resolve_pigu_binary",
]
__version__ = "1.2.7"
