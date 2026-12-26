#!/usr/bin/env python3
"""Forecast the weather with Open-Meteo (https://open-meteo.com), which is free
for private use. JSON comes in on stdin; what's printed goes to the agent."""
import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request

PLACE = "EZHARNESS_PLUGIN_WEATHER__PLACE"
URL = os.environ.get("EZHARNESS_PLUGIN_WEATHER__URL", "").strip().rstrip("/")
SKY = {
    0: "clear", 1: "mostly clear", 2: "partly cloudy", 3: "cloudy", 45: "fog", 48: "freezing fog", 51: "light drizzle", 53: "drizzle",
    55: "heavy drizzle", 56: "freezing drizzle", 57: "freezing drizzle", 61: "light rain", 63: "rain", 65: "heavy rain", 66: "freezing rain",
    67: "freezing rain", 71: "light snow", 73: "snow", 75: "heavy snow", 77: "snow grains", 80: "light showers", 81: "showers",
    82: "heavy showers", 85: "snow showers", 86: "heavy snow showers", 95: "thunderstorms", 96: "thunderstorms with hail", 99: "thunderstorms with hail",
}


def fail(why):
    print(why)
    sys.exit(1)


def get(host, path, **query):
    url = f"{URL or 'https://' + host}{path}?{urllib.parse.urlencode(query)}"
    try:
        with urllib.request.urlopen(url, timeout=15) as reply:
            return json.load(reply)
    except urllib.error.HTTPError as e:
        fail("That was too many requests for Open-Meteo. Try again later." if e.code == 429 else f"Open-Meteo answered with error {e.code}: {e.read(300).decode(errors='replace')}")
    except (OSError, ValueError) as e:
        fail(f"Open-Meteo can't be reached: {e}")


def find(place):
    """Where a place is. What comes after a comma says which one."""
    name, *rest = [p.strip() for p in place.split(",") if p.strip()] or [""]
    found = get("geocoding-api.open-meteo.com", "/v1/search", name=name, count=20 if rest else 1).get("results") or []
    for p in found:
        about = [str(p.get(k, "")).lower() for k in ("admin1", "admin2", "country", "country_code")]
        if all(r.lower() in about for r in rest):
            return p
    others = "; ".join(", ".join(filter(None, [p["name"], p.get("admin1"), p.get("country")])) for p in found[:5])
    fail(f"Open-Meteo doesn't know {place!r}." + (f" It knows: {others}" if others else " Try the nearest town."))


def number(value, unit="", digits=0):
    # Adding zero makes -0 plain 0.
    return "?" if value is None else f"{round(value, digits) + 0:.{digits}f}{unit}"


def most(values):
    return max((v for v in values if v is not None), default=None)


def sky(code):
    return SKY.get(code, "unknown")


def main():
    args = json.load(sys.stdin)
    place = str(args.get("place") or os.environ.get(PLACE) or "").strip()
    if not place:
        fail(f"Which place? Give `place`, or tell the user to put {PLACE}=Their town in ~/.ezharness/.env and restart ezharness.")
    try:
        days = min(max(int(args.get("days") or 3), 1), 7)
    except (TypeError, ValueError):
        fail("`days` must be a number")
    p = find(place)
    w = get(
        "api.open-meteo.com", "/v1/forecast", latitude=p["latitude"], longitude=p["longitude"], timezone="auto", forecast_days=max(days, 2),
        current="temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,wind_speed_10m",
        hourly="temperature_2m,precipitation_probability,weather_code",
        daily="weather_code,temperature_2m_max,temperature_2m_min,precipitation_sum,precipitation_probability_max,wind_speed_10m_max",
    )
    try:
        now, hour, day = w["current"], w["hourly"], w["daily"]
        print(", ".join(dict.fromkeys(filter(None, [p["name"], p.get("admin1"), p.get("country")]))) + f" ({w['timezone']})")
        print(f"Now, {now['time'].replace('T', ' ')}: {sky(now['weather_code'])}, {number(now['temperature_2m'], '°C')}, feels like {number(now['apparent_temperature'], '°C')}, "
              f"humidity {number(now['relative_humidity_2m'], '%')}, wind {number(now['wind_speed_10m'], ' km/h')}")
        print("\nNext 24 hours (chance of rain or snow is the highest in those 3 hours):")
        start = next((i for i, t in enumerate(hour["time"]) if t[:13] == now["time"][:13]), 0)
        for i in range(start, min(start + 24, len(hour["time"])), 3):
            print(f"  {hour['time'][i].replace('T', ' ')}: {sky(most(hour['weather_code'][i:i + 3]))}, {number(hour['temperature_2m'][i], '°C')}, {number(most(hour['precipitation_probability'][i:i + 3]), '%')} chance")
        print("\nBy day:")
        for i in range(min(days, len(day["time"]))):
            print(f"  {day['time'][i]}: {sky(day['weather_code'][i])}, {number(day['temperature_2m_min'][i])} to {number(day['temperature_2m_max'][i], '°C')}, "
                  f"rain or snow {number(day['precipitation_sum'][i], ' mm', 1)} ({number(day['precipitation_probability_max'][i], '%')} chance), wind up to {number(day['wind_speed_10m_max'][i], ' km/h')}")
    except (KeyError, TypeError, IndexError) as e:
        fail(f"Open-Meteo's answer makes no sense: {e!r}")
    print("\nSource: Open-Meteo.com")


main()
