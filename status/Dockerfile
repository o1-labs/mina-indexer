# Static status page for the mina-indexer, served by nginx (unprivileged image:
# uid 101, port 8080). Build from the repository root:
#   docker build -t mina-indexer-status status/
FROM nginxinc/nginx-unprivileged:1.27-alpine

# Where the daily checks publish their results (a public bucket prefix, with
# the trailing slash). The page reads them under /checks/.
ENV CHECKS_URL=https://storage.googleapis.com/mina-indexer-status/devnet/

COPY nginx.conf.template /etc/nginx/templates/default.conf.template
COPY index.html style.css app.js /usr/share/nginx/html/
COPY data/ /usr/share/nginx/html/data/

EXPOSE 8080
