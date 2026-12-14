/* Compiles against the generated header and static library, and runs offline checks: every
 * endpoint points at a closed local port. Run with bindings/c/tests/run-smoke.sh. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "pirateface.h"

static int failures = 0;
#define CHECK(cond) do { if (!(cond)) { fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); failures++; } } while (0)

static int last_code_is(const char *code) {
    char *err = pf_last_error();
    int ok = err != NULL && strstr(err, code) != NULL;
    pf_string_free(err);
    return ok;
}

int main(int argc, char **argv) {
    if (argc < 2) { fprintf(stderr, "usage: smoke <temp dir>\n"); return 2; }
    setenv("PF_API", "http://127.0.0.1:9", 1);
    setenv("HF_ENDPOINT", "http://127.0.0.1:9", 1);
    setenv("PF_NO_RESCUE", "1", 1);
    char opts[2048];
    snprintf(opts, sizeof opts, "{\"hfToken\": \"\", \"useSwarm\": false, \"hfCache\": \"%s/hub\", \"cacheDir\": \"%s/pf\"}", argv[1], argv[1]);

    pf_client *client = NULL;
    CHECK(pf_client_new(opts, &client) == PF_OK);
    CHECK(client != NULL);
    printf("pirateface %s\n", pf_version());

    char *out = NULL;
    CHECK(pf_plan(client, "{\"repo\": \"../etc\"}", NULL, &out) == PF_ERROR);
    CHECK(last_code_is("\"invalid\""));

    pf_cancel *token = pf_cancel_new();
    pf_cancel_cancel(token);
    CHECK(pf_download(client, "{\"repo\": \"org/model\"}", NULL, NULL, token, &out) == PF_ERROR);
    CHECK(last_code_is("\"cancelled\""));
    pf_cancel_free(token);

    CHECK(pf_get(client, "org/model", NULL, "config.json", NULL, NULL, NULL, &out) == PF_ERROR);
    CHECK(last_code_is("\"unreachable\""));
    CHECK(out == NULL);

    pf_client_free(client);
    if (failures) { fprintf(stderr, "%d failure(s)\n", failures); return 1; }
    printf("ok\n");
    return 0;
}
