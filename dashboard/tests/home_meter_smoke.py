import asyncio
import json
from pathlib import Path
from urllib.parse import urlsplit

from playwright.async_api import async_playwright


async def check_home_meter():
    assets = Path(__file__).resolve().parents[1] / "dist/assets"
    chunks = {p.stem for p in assets.glob("*.js.map")
              if any(s.endswith("/kit/pro/usage-meter.tsx") for s in json.loads(p.read_text())["sources"])}
    assert chunks, "Build dashboard with vite build --sourcemap and serve with vite preview on port 4173"
    async with async_playwright() as playwright:
        browser = await playwright.chromium.launch()
        page = await browser.new_page()
        requested = set()
        release = asyncio.Event()

        async def usage(route):
            await release.wait()
            await route.fulfill(json={"providers": [{
                "provider": "claude", "profile_id": "default", "stale": False,
                "buckets": [{"name": "5h", "limit": 100, "used": 40, "remaining": 60, "reset": 0}],
            }]})

        page.on("request", lambda req: requested.add(Path(urlsplit(req.url).path).name))
        await page.route("**/api/**", lambda route: route.fulfill(json={}))
        await page.route("**/api/auth/session", lambda route: route.fulfill(json={
            "ok": True, "authenticated": True, "auth_enabled": False, "csrf_token": "",
        }))
        await page.route("**/api/rate-limits", usage)
        async with page.expect_request("**/api/rate-limits"):
            await page.goto("http://127.0.0.1:4173/", wait_until="domcontentloaded")
        card = page.get_by_test_id("home-usage")
        await card.wait_for()
        await page.get_by_test_id("app-shell-frame").wait_for()
        print(await page.evaluate("""() => ({homeMs: performance.now(), jsBytes: performance.getEntriesByType('resource')
            .filter(r => r.name.endsWith('.js')).reduce((n, r) => n + r.transferSize, 0)})"""))
        initial = requested.copy()
        release.set()
        await card.locator("li [aria-label]").first.wait_for()
        print("meterMs", await page.evaluate("performance.now()"))
        await browser.close()
        assert chunks.isdisjoint(initial)
        assert chunks <= requested


if __name__ == "__main__":
    asyncio.run(check_home_meter())
