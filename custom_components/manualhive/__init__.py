"""Not the Manual Hive integration: HACS metadata only (see README.md).

HACS installs Manual Hive from the ``manualhive.zip`` asset of a release
(``hacs.json``: ``zip_release``). This folder is what a download of a
branch instead of a release gets; it has no integration code, so it only
says so in the log and refuses to set up.
"""

from __future__ import annotations

import logging

_LOGGER = logging.getLogger(__name__)

MESSAGE = (
    "This is not the Manual Hive integration but the HACS metadata folder of "
    "its repository (a branch was installed instead of a release). In HACS, "
    "redownload Manual Hive and pick a release version, or copy "
    "integrations/home-assistant/custom_components/manualhive by hand."
)

_LOGGER.error(MESSAGE)


async def async_setup(hass, config) -> bool:
    """Refuses to set up (see the module docs)."""
    _LOGGER.error(MESSAGE)
    return False
