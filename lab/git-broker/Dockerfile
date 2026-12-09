FROM golang:1.25-alpine AS build
WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY *.go ./
RUN CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o /git-broker .

FROM gcr.io/distroless/static:nonroot
COPY --from=build /git-broker /git-broker
USER 65532:65532
ENTRYPOINT ["/git-broker"]
