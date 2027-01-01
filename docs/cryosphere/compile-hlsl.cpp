// Local Windows preview build only. Implements the small FXC command subset
// used by gpui-fast-d3d11 using the Windows Direct3D shader compiler.
#include <d3dcompiler.h>
#include <cstdio>
#include <cwchar>
#include <string>

static std::string ascii(const wchar_t *s) {
    std::string out;
    while (*s) {
        if (*s > 127) return {};
        out.push_back(static_cast<char>(*s++));
    }
    return out;
}

int wmain(int argc, wchar_t **argv) {
    std::string profile, entry;
    const wchar_t *output = nullptr;
    UINT flags = 0;
    for (int i = 1; i < argc - 1; ++i) {
        const std::wstring arg(argv[i]);
        if (arg == L"/nologo") continue;
        if (arg == L"/Od") flags |= D3DCOMPILE_SKIP_OPTIMIZATION;
        else if (arg == L"/Zi") flags |= D3DCOMPILE_DEBUG;
        else if (arg == L"/O3") flags |= D3DCOMPILE_OPTIMIZATION_LEVEL3;
        else if (arg == L"/T" && i + 2 < argc) profile = ascii(argv[++i]);
        else if (arg == L"/E" && i + 2 < argc) entry = ascii(argv[++i]);
        else if (arg == L"/Fo" && i + 2 < argc) output = argv[++i];
        else return 2;
    }
    if (profile.empty() || entry.empty() || !output) return 2;

    ID3DBlob *code = nullptr, *diagnostics = nullptr;
    const HRESULT result = D3DCompileFromFile(
        argv[argc - 1], nullptr, D3D_COMPILE_STANDARD_FILE_INCLUDE,
        entry.c_str(), profile.c_str(), flags, 0, &code, &diagnostics);
    if (diagnostics) {
        std::fwrite(diagnostics->GetBufferPointer(), 1, diagnostics->GetBufferSize(), stderr);
        diagnostics->Release();
    }
    if (FAILED(result) || !code) return 1;
    const HRESULT saved = D3DWriteBlobToFile(code, output, TRUE);
    code->Release();
    return FAILED(saved) ? 1 : 0;
}
