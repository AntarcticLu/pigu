"""Zero-dependency Python SDK for the pure-Rust Pigu AI workspace kernel."""

from .client import Pigu, PiguApiError, PiguClient
from .rpc import PiguRpc, PiguRpcError

__all__ = [
    "Pigu",
    "PiguApiError",
    "PiguClient",
    "PiguRpc",
    "PiguRpcError",
]
__version__ = "1.2.7"
