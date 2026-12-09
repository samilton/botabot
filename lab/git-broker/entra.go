package main

import (
	"context"
	"errors"
	"net/http"
	"slices"
	"strings"

	"github.com/MicahParks/keyfunc/v3"
	"github.com/golang-jwt/jwt/v5"
)

// EntraVerifier checks the person's Entra access token on the linking endpoints. The kagent
// gateway already checks it; the broker checks again because it holds people's GitHub tokens.
type EntraVerifier struct {
	issuer, audience string
	keys             keyfunc.Keyfunc
}

func NewEntraVerifier(ctx context.Context, issuer, jwksURI, audience string) (*EntraVerifier, error) {
	if issuer == "" || jwksURI == "" || audience == "" {
		return nil, errors.New("ENTRA_ISSUER, ENTRA_JWKS_URI and ENTRA_AUDIENCE are required")
	}
	keys, err := keyfunc.NewDefaultCtx(ctx, []string{jwksURI})
	if err != nil {
		return nil, err
	}
	return &EntraVerifier{issuer: issuer, audience: audience, keys: keys}, nil
}

// Person returns the caller's Entra object id, if their token is valid and carries a Botabot role.
func (v *EntraVerifier) Person(r *http.Request) (string, error) {
	raw, ok := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer ")
	if !ok || raw == "" {
		return "", errors.New("sign in to Botabot first")
	}
	var claims struct {
		jwt.RegisteredClaims
		OID   string   `json:"oid"`
		Roles []string `json:"roles"`
	}
	_, err := jwt.ParseWithClaims(raw, &claims, v.keys.Keyfunc,
		jwt.WithIssuer(v.issuer), jwt.WithAudience(v.audience), jwt.WithExpirationRequired(),
		jwt.WithValidMethods([]string{"RS256"}))
	if err != nil {
		return "", errors.New("your sign-in isn't valid here: " + err.Error())
	}
	if claims.OID == "" {
		return "", errors.New("your sign-in has no object id")
	}
	if !slices.Contains(claims.Roles, "Botabot.User") && !slices.Contains(claims.Roles, "Botabot.Admin") {
		return "", errors.New("your account has no Botabot role")
	}
	return claims.OID, nil
}
