"""Mistral Chat Completions (its own format, close to OpenAI's), streamed.

`mistral:mistral-small-latest` reads images and can answer without reasoning
first. Mistral refuses a request with a field it does not know ("Extra inputs
are not permitted"), so nothing but what its API reference lists is sent: no
`stream_options`. Whether the token counts come without it is untested: the
chat completion page shows them, the known limitations page says they do not."""

from __future__ import annotations

from contextlib import aclosing
from typing import AsyncGenerator, Sequence

from .base import Frame, Message, ProviderError, ToolSpec
from .openai_compatible import OpenAICompatibleProvider


def reasoning_effort(model: str) -> str | None:
    """The least reasoning `model` takes (docs.mistral.ai, "Reasoning", read
    2026-12-29): it would delay the first command and use up max_tokens. None:
    the page does not say that the model takes an effort."""
    model = model.strip().lower()
    if model.startswith(
        ("mistral-small-latest", "mistral-small-2603", "mistral-small-4", "mistral-medium-latest", "mistral-medium-3-5")
    ):
        return "none"
    # Always reasons, at high effort unless told.
    if model == "mistral-large" or model.startswith(("mistral-large-latest", "mistral-large-4")):
        return "low"
    return None


class MistralProvider(OpenAICompatibleProvider):
    vendor = "mistral"

    def __init__(self, model: str, api_key: str | None, base_url: str):
        super().__init__(model, api_key, base_url)
        self.effort = reasoning_effort(model)

    def headers(self) -> dict[str, str]:
        if not self._key:
            raise ProviderError("no Mistral API key (set MISTRAL_API_KEY)")
        return super().headers()

    def payload(self, messages: list[Message], images: Sequence[Frame], max_tokens: int) -> dict:
        p = super().payload(messages, images, max_tokens)
        del p["stream_options"]
        if self.effort:
            p["reasoning_effort"] = self.effort
        return p

    async def stream(
        self,
        messages: list[Message],
        *,
        images: Sequence[Frame] = (),
        tools: Sequence[ToolSpec] = (),
        max_tokens: int = 800,
    ) -> AsyncGenerator[str, None]:
        try:
            async with aclosing(super().stream(messages, images=images, max_tokens=max_tokens)) as reply:
                async for text in reply:
                    yield text
            return
        except ProviderError as exc:
            # A "-latest" name moves to newer models, which may refuse the
            # effort: ask once more without it, and leave it out if that works.
            if exc.status not in (400, 422) or not self.effort or self.timing.first_token_at is not None:
                raise
        effort, self.effort = self.effort, None
        try:
            async with aclosing(super().stream(messages, images=images, max_tokens=max_tokens)) as reply:
                async for text in reply:
                    yield text
        except Exception:
            if self.timing.first_token_at is None:  # it was not the effort, or nobody knows
                self.effort = effort
            raise


def create(model: str, config) -> MistralProvider:
    return MistralProvider(model, config.api_key("mistral"), config.base_url("mistral"))
