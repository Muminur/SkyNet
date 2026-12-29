"""Groq Chat Completions (OpenAI format), streamed.

`groq:qwen/qwen3.8-27b` is Groq's vision model (console.groq.com/docs/vision)."""

from __future__ import annotations

from typing import Sequence

from .base import Frame, Message, ProviderError
from .openai_compatible import OpenAICompatibleProvider

# Groq's vision model takes at most 3 images per request (the same page).
MAX_IMAGES = 3


class GroqProvider(OpenAICompatibleProvider):
    vendor = "groq"

    def headers(self) -> dict[str, str]:
        if not self._key:
            raise ProviderError("no Groq API key (set GROQ_API_KEY)")
        return super().headers()

    def payload(self, messages: list[Message], images: Sequence[Frame], max_tokens: int) -> dict:
        p = super().payload(messages, images[-MAX_IMAGES:], max_tokens)  # the newest
        del p["stream_options"]
        p["max_completion_tokens"] = p.pop("max_tokens")  # Groq deprecated max_tokens
        return p


def create(model: str, config) -> GroqProvider:
    return GroqProvider(model, config.api_key("groq"), config.base_url("groq"))
