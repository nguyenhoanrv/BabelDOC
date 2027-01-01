/* Takes the unused glyphs out of every font, which the `mupdf` crate cannot do. An error inside MuPDF jumps out with longjmp and must not
   cross Rust: it is caught here. The context is the function's own, so a failure cannot touch the caller's.

   The crate that builds MuPDF does not tell where its headers are, so the few things used here are declared as in
   mupdf/include/mupdf/fitz/{system,context}.h and mupdf/include/mupdf/pdf/{document,font}.h. `fz_try` and its friends are macros there. */
#include <setjmp.h>
#include <stddef.h>
#include <string.h>

#if defined(__unix__) || defined(__APPLE__)
typedef sigjmp_buf fz_jmp_buf;
#define fz_setjmp(BUF) sigsetjmp(BUF, 0)
#else
typedef jmp_buf fz_jmp_buf;
#define fz_setjmp(BUF) setjmp(BUF)
#endif

typedef struct fz_context fz_context;
typedef struct pdf_document pdf_document;
fz_context *fz_new_context_imp(const void *alloc, const void *locks, size_t max_store, const char *version);
void fz_drop_context(fz_context *ctx);
void fz_register_document_handlers(fz_context *ctx);
fz_jmp_buf *fz_push_try(fz_context *ctx);
int fz_do_try(fz_context *ctx);
int fz_do_always(fz_context *ctx);
int fz_do_catch(fz_context *ctx);
void fz_var_imp(void *var);
const char *fz_caught_message(fz_context *ctx);
void fz_ignore_error(fz_context *ctx);
pdf_document *pdf_open_document(fz_context *ctx, const char *filename);
void pdf_drop_document(fz_context *ctx, pdf_document *doc);
void pdf_subset_fonts(fz_context *ctx, pdf_document *doc, int pages_len, const int *pages);
void pdf_save_document(fz_context *ctx, pdf_document *doc, const char *filename, const void *options);

/* FZ_VERSION of the MuPDF in `mupdf-sys`, whose version Cargo.toml fixes for this reason: no context is made for another one. */
#define VERSION "1.27.2"
#define STORE_SIZE ((size_t)256 << 20)

/* The file is saved with the default options, not compressed. */
int babeldoc_engine_subset(const char *from, const char *to, char *message, size_t size)
{
	fz_context *ctx = fz_new_context_imp(NULL, NULL, STORE_SIZE, VERSION);
	pdf_document *doc = NULL;
	int failed = 0;
	message[0] = 0;
	if (!ctx)
		return 1;
	fz_var_imp((void *)&doc);
	if (!fz_setjmp(*fz_push_try(ctx)))
		if (fz_do_try(ctx))
		{
			fz_register_document_handlers(ctx);
			doc = pdf_open_document(ctx, from);
			pdf_subset_fonts(ctx, doc, 0, NULL);
			pdf_save_document(ctx, doc, to, NULL);
		}
	if (fz_do_always(ctx))
		pdf_drop_document(ctx, doc);
	if (fz_do_catch(ctx))
	{
		strncpy(message, fz_caught_message(ctx), size - 1);
		message[size - 1] = 0;
		fz_ignore_error(ctx);
		failed = 1;
	}
	fz_drop_context(ctx);
	return failed;
}
