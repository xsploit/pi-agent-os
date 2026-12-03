# Builds the Android app (a Trusted Web Activity: the Pi's page full screen in Chrome).
FROM node:22-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends openjdk-17-jdk-headless unzip && rm -rf /var/lib/apt/lists/*
ENV ANDROID_HOME=/opt/android JAVA_HOME=/usr/lib/jvm/java-17-openjdk-amd64
RUN mkdir -p $ANDROID_HOME/cmdline-tools && cd /tmp \
 && curl -fsSL -o tools.zip https://dl.google.com/android/repository/commandlinetools-linux-11076708_latest.zip \
 && unzip -q tools.zip && mv cmdline-tools $ANDROID_HOME/cmdline-tools/latest && rm tools.zip \
 && yes | $ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager --licenses >/dev/null \
 && $ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager "platforms;android-35" "platforms;android-36" "build-tools;35.0.0" "build-tools;36.1.0" >/dev/null
# Bubblewrap looks for the tools in $ANDROID_HOME/bin
RUN ln -s $ANDROID_HOME/cmdline-tools/latest/bin $ANDROID_HOME/bin
WORKDIR /work
RUN npm init -y >/dev/null && npm install --no-audit --no-fund @bubblewrap/core@1 >/dev/null
COPY build.js /work/build.js
ENTRYPOINT ["node", "/work/build.js"]
