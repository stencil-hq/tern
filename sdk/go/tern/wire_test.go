package tern

import (
	"errors"
	"reflect"
	"testing"
)

func TestHeadersThatBreakFramingAreRefused(t *testing.T) {
	refused := func(what string, err error) {
		t.Helper()
		if !errors.Is(err, ErrInvalidHeader) {
			t.Errorf("%s: %v", what, err)
		}
	}
	body := []byte("0123456789ab")
	for _, text := range []string{
		"image/png\x1b\\\x1b]52;c;eA==\x07", "text/plain; charset=utf-8", "a;b", "a b", "a\x7f", "é", "\xff",
	} {
		_, _, err := EncodeBlob([]byte("hi"), text, DefaultAPC, "1")
		refused("mime "+text, err)
		_, err = Encode(text, nil, body, DefaultAPC, "1")
		refused("verb "+text, err)
		_, err = Encode(VerbFrame, []Param{{text, "v"}}, body, DefaultAPC, "1")
		refused("key "+text, err)
		_, err = Encode(VerbFrame, nil, body, 10, text)
		refused("chunk id "+text, err)
	}
	_, err := Encode("", nil, body, DefaultAPC, "1")
	refused("empty verb", err)
	for _, key := range []string{"", "a=b"} {
		_, err = Encode(VerbFrame, []Param{{key, "v"}}, body, DefaultAPC, "1")
		refused("key "+key, err)
	}
}

func TestAllowedHeaderBytesReadBack(t *testing.T) {
	want := Message{VerbBlob, []Param{{"A-z_9", "!~=:<"}, {"empty", ""}}, []byte("aGk=")}
	out, err := Encode(want.Verb, want.Params, want.Body, DefaultAPC, "1")
	if err != nil {
		t.Fatal(err)
	}
	got, ok := SplitMessage(out[len("\x1b_tsp;") : len(out)-len("\x1b\\")])
	if !ok || !reflect.DeepEqual(got, want) {
		t.Fatalf("got %+v", got)
	}
}

func TestBlobRefusedForItsMimeSendsNothingAndCanBeRetried(t *testing.T) {
	w := new(faultWriter)
	s := memorySession(w)
	if _, err := s.Blob([]byte("hello"), "text/plain; charset=utf-8"); !errors.Is(err, ErrInvalidHeader) {
		t.Fatal(err)
	}
	if w.Len() != 0 {
		t.Fatalf("sent %q", w.String())
	}
	if _, err := s.Blob([]byte("hello"), "text/plain"); err != nil {
		t.Fatal(err)
	}
	if got := w.String(); got != "\x1b_tsp;b;mime=text/plain;aGVsbG8=\x1b\\" {
		t.Fatalf("sent %q", got)
	}
}
