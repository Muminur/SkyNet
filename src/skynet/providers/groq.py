"""Groq Chat Completions (OpenAI format), streamed.

`groq:qwen/qwen3.8-27b` is Groq's vision model (console.groq.com/docs/vision),
a preview there: it may change or go at short notice."""

from __future__ import annotations

from typing import Sequence

from .base import Frame, Message, ProviderError
from .openai_compatible import OpenAICompatibleProvider

VISION_MODEL = "qwen/qwen3.8-27b"


class GroqProvider(OpenAICompatibleProvider):
    vendor = "groq"
    max_images = 3  # per request, Groq's vision model (the same page)

    def headers(self) -> dict[str, str]:
        if not self._key:
            raise ProviderError("no Groq API key (set GROQ_API_KEY)")
        return super().headers()

    def payload(self, messages: list[Message], images: Sequence[Frame], max_tokens: int) -> dict:
        p = super().payload(messages, images, max_tokens)
        del p["stream_options"]
        p["max_completion_tokens"] = p.pop("max_tokens")  # Groq deprecated max_tokens
        if self.model == VISION_MODEL:
            # Groq's pages disagree on whether it thinks unless told. It would
            # delay the first command and use up the reply.
            p["reasoning_effort"] = "none"
        return p


def create(model: str, config) -> GroqProvider:
    return GroqProvider(model, config.api_key("groq"), config.base_url("groq"))
