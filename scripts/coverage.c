/* Ends the coverage of a rejected run at the rejected declaration.

Printing the kernel's error calls back into the kernel, so the profile is written
before the error returns and what follows is discarded. `build_kernel.py` renames
the kernel's own `lean_add_decl` to `kernel_add_decl`. */
#include <lean/lean.h>

int __llvm_profile_write_file(void);
void __llvm_profile_set_filename(char const *);
lean_object *kernel_add_decl(lean_object *, size_t, size_t, b_lean_obj_arg, b_lean_obj_arg);

LEAN_EXPORT lean_object *lean_add_decl(lean_object *env, size_t max_heartbeat, size_t max_rec_depth,
                                       b_lean_obj_arg decl, b_lean_obj_arg cancel_token) {
    lean_object *result = kernel_add_decl(env, max_heartbeat, max_rec_depth, decl, cancel_token);
    if (lean_ptr_tag(result) == 0) { /* Except.error */
        __llvm_profile_write_file();
        __llvm_profile_set_filename("/dev/null");
    }
    return result;
}
