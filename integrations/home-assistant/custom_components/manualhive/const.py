"""Constants of the Manual Hive integration."""

from __future__ import annotations

from datetime import timedelta
from typing import Final

DOMAIN: Final = "manualhive"

CONF_VERIFY_SSL: Final = "verify_ssl"
CONF_SCAN_INTERVAL: Final = "scan_interval"

#: Minutes between two polls of the summary (one request each).
DEFAULT_SCAN_MINUTES: Final = 15
MIN_SCAN_MINUTES: Final = 1
MAX_SCAN_MINUTES: Final = 1440

SUMMARY_PATH: Final = "/api/ha/summary"
DONE_PATH: Final = "/api/tasks/{id}/done"
#: The summary schema this integration understands.
SCHEMA_VERSION: Final = 1

REQUEST_TIMEOUT: Final = timedelta(seconds=20)
