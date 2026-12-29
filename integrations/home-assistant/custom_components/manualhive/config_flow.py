"""Config flow: the Manual Hive address and a ``home-assistant`` token,
checked against the summary; options: the poll interval."""

from __future__ import annotations

from collections.abc import Mapping
import logging
from typing import Any

from homeassistant.config_entries import (
    ConfigEntry,
    ConfigFlow,
    ConfigFlowResult,
    OptionsFlow,
)
from homeassistant.const import CONF_TOKEN, CONF_URL
from homeassistant.core import callback
from homeassistant.helpers.aiohttp_client import async_get_clientsession
from homeassistant.helpers.selector import (
    NumberSelector,
    NumberSelectorConfig,
    NumberSelectorMode,
    TextSelector,
    TextSelectorConfig,
    TextSelectorType,
)
import probatio as vol
from yarl import URL

from .api import (
    ManualHiveAuthError,
    ManualHiveClient,
    ManualHiveError,
    ManualHiveScopeError,
    canonical_url,
    instance_id_of,
    normalize_url,
)
from .const import (
    CONF_SCAN_INTERVAL,
    CONF_VERIFY_SSL,
    DEFAULT_SCAN_MINUTES,
    DOMAIN,
    MAX_SCAN_MINUTES,
    MIN_SCAN_MINUTES,
)

_LOGGER = logging.getLogger(__name__)

TOKEN_SELECTOR = TextSelector(TextSelectorConfig(type=TextSelectorType.PASSWORD))


def _user_schema(defaults: Mapping[str, Any]) -> vol.Schema:
    return vol.Schema(
        {
            vol.Required(CONF_URL, default=defaults.get(CONF_URL, "")): TextSelector(
                TextSelectorConfig(type=TextSelectorType.URL)
            ),
            vol.Required(CONF_TOKEN): TOKEN_SELECTOR,
            vol.Optional(CONF_VERIFY_SSL, default=defaults.get(CONF_VERIFY_SSL, True)): bool,
        }
    )


async def _validate(
    flow: ConfigFlow, url: str, token: str, verify_ssl: bool
) -> tuple[dict[str, str], dict[str, Any] | None]:
    """Errors (by field) and the summary."""
    try:
        parsed = URL(url)
    except ValueError:
        return {CONF_URL: "invalid_url"}, None
    if parsed.scheme not in ("http", "https") or not parsed.host:
        return {CONF_URL: "invalid_url"}, None
    session = async_get_clientsession(flow.hass, verify_ssl=verify_ssl)
    client = ManualHiveClient(session, url, token)
    try:
        fetched = await client.summary()
    except ManualHiveAuthError:
        return {"base": "invalid_auth"}, None
    except ManualHiveScopeError:
        return {"base": "wrong_scope"}, None
    except ManualHiveError as err:
        _LOGGER.debug("Manual Hive check failed: %s", err)
        return {"base": "cannot_connect"}, None
    return {}, fetched.data


class ManualHiveConfigFlow(ConfigFlow, domain=DOMAIN):
    """Adds a Manual Hive server."""

    VERSION = 1

    async def async_step_user(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        """Address and token."""
        errors: dict[str, str] = {}
        if user_input is not None:
            url = normalize_url(user_input[CONF_URL])
            self._async_abort_entries_match({CONF_URL: url})
            verify = bool(user_input.get(CONF_VERIFY_SSL, True))
            errors, summary = await _validate(self, url, user_input[CONF_TOKEN], verify)
            if not errors:
                # One entry per server, whichever address reaches it: the
                # server's instance id, else the address in one spelling.
                await self.async_set_unique_id(instance_id_of(summary or {}) or canonical_url(url))
                self._abort_if_unique_id_configured()
                host = URL(url).host or url
                return self.async_create_entry(
                    title=f"Manual Hive ({host})",
                    data={
                        CONF_URL: url,
                        CONF_TOKEN: user_input[CONF_TOKEN].strip(),
                        CONF_VERIFY_SSL: verify,
                    },
                )
        return self.async_show_form(
            step_id="user",
            data_schema=_user_schema(user_input or {}),
            errors=errors,
        )

    async def async_step_reauth(self, entry_data: Mapping[str, Any]) -> ConfigFlowResult:
        """The token stopped working."""
        return await self.async_step_reauth_confirm()

    async def async_step_reauth_confirm(
        self, user_input: dict[str, Any] | None = None
    ) -> ConfigFlowResult:
        """A new token for the same server."""
        entry = self._get_reauth_entry()
        errors: dict[str, str] = {}
        if user_input is not None:
            errors, _ = await _validate(
                self,
                entry.data[CONF_URL],
                user_input[CONF_TOKEN],
                entry.data.get(CONF_VERIFY_SSL, True),
            )
            if not errors:
                return self.async_update_reload_and_abort(
                    entry,
                    data_updates={CONF_TOKEN: user_input[CONF_TOKEN].strip()},
                )
        return self.async_show_form(
            step_id="reauth_confirm",
            data_schema=vol.Schema({vol.Required(CONF_TOKEN): TOKEN_SELECTOR}),
            description_placeholders={"url": entry.data[CONF_URL]},
            errors=errors,
        )

    @staticmethod
    @callback
    def async_get_options_flow(config_entry: ConfigEntry) -> OptionsFlow:
        """The poll interval."""
        return ManualHiveOptionsFlow()


class ManualHiveOptionsFlow(OptionsFlow):
    """How often to poll."""

    async def async_step_init(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        """Minutes between polls."""
        if user_input is not None:
            return self.async_create_entry(
                data={CONF_SCAN_INTERVAL: int(user_input[CONF_SCAN_INTERVAL])}
            )
        current = self.config_entry.options.get(CONF_SCAN_INTERVAL, DEFAULT_SCAN_MINUTES)
        return self.async_show_form(
            step_id="init",
            data_schema=vol.Schema(
                {
                    vol.Required(CONF_SCAN_INTERVAL, default=current): NumberSelector(
                        NumberSelectorConfig(
                            min=MIN_SCAN_MINUTES,
                            max=MAX_SCAN_MINUTES,
                            step=1,
                            mode=NumberSelectorMode.BOX,
                            unit_of_measurement="min",
                        )
                    ),
                }
            ),
        )
