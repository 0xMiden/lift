FROM node:22-bookworm-slim AS build
WORKDIR /web
COPY package*.json ./
COPY ui/package.json ./ui/
COPY apps/scd/package.json ./apps/scd/
COPY apps/fidc/package.json ./apps/fidc/
COPY apps/debtor/package.json ./apps/debtor/
COPY apps/ccb-issuer/package.json ./apps/ccb-issuer/
COPY apps/brl-issuer/package.json ./apps/brl-issuer/
COPY apps/credit/package.json ./apps/credit/
RUN npm ci --no-audit --no-fund

ARG APP
ENV NEXT_TELEMETRY_DISABLED=1
COPY ui ./ui
COPY apps/${APP} ./apps/${APP}
COPY docker.next.config.mjs ./apps/${APP}/next.config.mjs
RUN npm run build --workspace="@lift/${APP}"

FROM node:22-bookworm-slim
ENV NODE_ENV=production NEXT_TELEMETRY_DISABLED=1 HOSTNAME=0.0.0.0 PORT=3000
ARG APP
WORKDIR /web
COPY --from=build /web/apps/${APP}/.next/standalone ./
COPY --from=build /web/apps/${APP}/.next/static ./apps/${APP}/.next/static
WORKDIR /web/apps/${APP}
# Where a credit desk keeps who holds its seat, when a volume is mounted there. A new volume
# takes the directory's owner from here.
RUN install -d -o node -g node -m 0700 /run/credit-seat
USER node
EXPOSE 3000
CMD ["node", "server.js"]
