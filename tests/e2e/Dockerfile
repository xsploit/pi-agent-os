FROM debian:trixie AS lswt
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl gcc libc6-dev make pkg-config libwayland-dev
RUN curl -fsSLo /tmp/source.tgz https://distfiles.alpinelinux.org/distfiles/v3.22/lswt-2.0.0.tar.gz \
    && echo "8e23cc5c00bb715b0a1610938111cb76eb9efe1eea87408123620a8a7155e6ab  /tmp/source.tgz" | sha256sum -c - \
    && tar -xf /tmp/source.tgz && make -C lswt-v2.0.0 lswt

FROM debian:trixie AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    labwc grim wlrctl wtype wl-clipboard libnotify-bin inotify-tools dbus \
    at-spi2-core python3 python3-gi gir1.2-atspi-2.0 chromium curl jq sqlite3 \
    procps util-linux systemd libgl1-mesa-dri \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd agentsock && groupadd agentctl \
    && useradd -m -s /bin/bash -G agentsock,agentctl pi \
    && useradd -r -m -s /bin/bash -G agentsock agent
COPY --from=lswt /lswt-v2.0.0/lswt /usr/local/bin/lswt
FROM runtime
COPY os/stage-agent/files/org.piagent.Agent1.conf /usr/share/dbus-1/system.d/
COPY build/out/x86_64/agentd /usr/bin/agentd
RUN chmod 755 /usr/bin/agentd && ln -s agentd /usr/bin/agent
COPY tests/e2e /suite
WORKDIR /suite
ENTRYPOINT ["timeout","--kill-after=5s","570s","bash","entrypoint.sh"]
