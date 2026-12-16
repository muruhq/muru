"""A Django application of an ordinary size, for the Free threading page.

It has the admin and the applications the admin needs, so that a worker
holds what a Django site's does, and one page of its own:

    /orders   a table of 100 orders, rendered from a template
    /hello    a 14 byte response, for the check that the server is up

No request uses a database: a view's queries would measure the database.
"""

from __future__ import annotations

import datetime

import django
from django.conf import settings

TEMPLATE = """{% load humanize %}<!doctype html>
<title>{% block title %}Orders{% endblock %}</title>
<table>
{% for order in orders %}
<tr class="{% cycle 'odd' 'even' %}">
<td><a href="{% url 'order' order.id %}">{{ order.name|title }}</a></td>
<td>{{ order.placed|date:"j F Y" }}</td>
<td>{{ order.total|floatformat:2|intcomma }}</td>
<td>{% if order.paid %}Paid{% else %}Due{% endif %}</td>
</tr>
{% endfor %}
</table>
"""

# Naming the loaders leaves out the one that keeps compiled templates, which
# Django adds by itself otherwise, so it is named too.

LOADERS = [
    ("django.template.loaders.locmem.Loader", {"orders.html": TEMPLATE}),
    "django.template.loaders.app_directories.Loader",
]

settings.configure(
    SECRET_KEY="a benchmark has no secrets",
    ALLOWED_HOSTS=["*"],
    ROOT_URLCONF=__name__,
    USE_TZ=True,
    INSTALLED_APPS=[
        "django.contrib.admin",
        "django.contrib.auth",
        "django.contrib.contenttypes",
        "django.contrib.humanize",
        "django.contrib.messages",
        "django.contrib.sessions",
    ],
    MIDDLEWARE=[
        "django.middleware.security.SecurityMiddleware",
        "django.contrib.sessions.middleware.SessionMiddleware",
        "django.middleware.common.CommonMiddleware",
        "django.middleware.csrf.CsrfViewMiddleware",
        "django.contrib.auth.middleware.AuthenticationMiddleware",
        "django.contrib.messages.middleware.MessageMiddleware",
    ],
    DATABASES={"default": {"ENGINE": "django.db.backends.sqlite3", "NAME": ":memory:"}},
    TEMPLATES=[
        {
            "BACKEND": "django.template.backends.django.DjangoTemplates",
            "OPTIONS": {
                "context_processors": [
                    "django.template.context_processors.request",
                    "django.contrib.auth.context_processors.auth",
                    "django.contrib.messages.context_processors.messages",
                ],
                "loaders": [("django.template.loaders.cached.Loader", LOADERS)],
            },
        }
    ],
)
django.setup()

from django.contrib import admin  # noqa: E402
from django.core.wsgi import get_wsgi_application  # noqa: E402
from django.http import HttpRequest, HttpResponse  # noqa: E402
from django.shortcuts import render  # noqa: E402
from django.urls import path  # noqa: E402

ORDERS = [
    {
        "id": number,
        "name": f"order number {number}",
        "placed": datetime.date(2026, 1, 1) + datetime.timedelta(days=number),
        "total": number * 1234.5,
        "paid": number % 3 == 0,
    }
    for number in range(100)
]


def hello(request: HttpRequest) -> HttpResponse:
    return HttpResponse(b"Hello, World!\n", content_type="text/plain")


def orders(request: HttpRequest) -> HttpResponse:
    return render(request, "orders.html", {"orders": ORDERS})


def order(request: HttpRequest, number: int) -> HttpResponse:
    return HttpResponse(ORDERS[number]["name"])


urlpatterns = [
    path("hello", hello),
    path("orders", orders),
    path("orders/<int:number>", order, name="order"),
    path("admin/", admin.site.urls),
]
application = get_wsgi_application()
