// The id table and the binding renumbering come from lsfg-vk 1.0
// (src/extract/extract.cpp, src/extract/trans.cpp), MIT. Only DXBC ids 255-302 are read.
#include "translate.hpp"

#include <pe-parse/parse.h>

#include <dxbc/dxbc_modinfo.h>
#include <dxbc/dxbc_module.h>
#include <dxbc/dxbc_reader.h>

#include <algorithm>
#include <array>
#include <cstdint>
#include <cstring>
#include <stdexcept>
#include <unordered_map>

namespace {

// name, resource id, and what the graph binds to it: constant buffers, samplers, textures, storage
// images (framegen/v3.1p_src/shaders). a DLL whose shader declares something else is refused.
struct Entry { const char* name; uint32_t id; std::array<int, 4> layout; };
const std::vector<Entry> table = {
    { "p_mipmaps", 255, { 1, 1, 1, 7 } }, { "p_generate", 256, { 1, 2, 5, 1 } },
    { "p_alpha[0]", 290, { 0, 1, 1, 1 } }, { "p_alpha[1]", 291, { 0, 1, 1, 1 } }, { "p_alpha[2]", 292, { 0, 1, 1, 2 } }, { "p_alpha[3]", 293, { 0, 1, 2, 2 } },
    { "p_beta[0]", 298, { 0, 1, 6, 2 } }, { "p_beta[1]", 299, { 0, 1, 2, 2 } }, { "p_beta[2]", 300, { 0, 1, 2, 2 } }, { "p_beta[3]", 301, { 0, 1, 2, 2 } }, { "p_beta[4]", 302, { 1, 1, 2, 6 } },
    { "p_gamma[0]", 280, { 1, 2, 5, 3 } }, { "p_gamma[1]", 282, { 0, 1, 3, 2 } }, { "p_gamma[2]", 283, { 0, 1, 2, 2 } }, { "p_gamma[3]", 284, { 0, 1, 2, 2 } }, { "p_gamma[4]", 285, { 1, 2, 4, 1 } },
    { "p_delta[0]", 280, { 1, 2, 5, 3 } }, { "p_delta[1]", 286, { 0, 1, 3, 2 } }, { "p_delta[2]", 287, { 0, 1, 2, 2 } }, { "p_delta[3]", 288, { 0, 1, 2, 2 } }, { "p_delta[4]", 289, { 1, 2, 4, 1 } },
    { "p_delta[5]", 281, { 1, 2, 6, 1 } }, { "p_delta[6]", 294, { 0, 1, 1, 1 } }, { "p_delta[7]", 295, { 0, 1, 1, 1 } }, { "p_delta[8]", 296, { 0, 1, 1, 1 } }, { "p_delta[9]", 297, { 1, 2, 2, 1 } },
};

int onResource(void* out, const peparse::resource& res) {
    if (res.type == peparse::RT_RCDATA && res.buf != nullptr && res.buf->bufLen > 0) {
        auto& resources = *static_cast<std::unordered_map<uint32_t, std::vector<uint8_t>>*>(out);
        resources[res.name].assign(res.buf->buf, res.buf->buf + res.buf->bufLen);
    }
    return 0;
}

struct Binding { uint32_t index{}; uint32_t offset{}; };

// counts the declarations in a DXBC shader's code chunk. every read is bounded: the file is the user's.
std::array<int, 4> declared(const std::vector<uint8_t>& dxbc) {
    const auto word = [&](size_t at) {
        uint32_t value = 0;
        if (at + 4 <= dxbc.size()) std::memcpy(&value, dxbc.data() + at, 4);
        return value;
    };
    std::array<int, 4> count{};
    for (uint32_t i = 0; i < std::min(word(28), 64u); i++) {
        const size_t chunk = word(32 + 4 * i);
        if (word(chunk) != 0x58454853u && word(chunk) != 0x52444853u) // "SHEX", "SHDR"
            continue;
        const size_t end = std::min<size_t>(chunk + 8 + word(chunk + 4), dxbc.size());
        for (size_t at = chunk + 16; at + 4 <= end;) {
            const uint32_t op = word(at) & 0x7ff;
            const uint32_t length = op == 0x35 ? word(at + 4) : (word(at) >> 24) & 0x7f; // 0x35: custom data
            if (op == 0x59) count[0]++;
            else if (op == 0x5a) count[1]++;
            else if (op == 0x58 || op == 0xa1 || op == 0xa2) count[2]++;
            else if (op >= 0x9c && op <= 0x9e) count[3]++;
            if (length == 0) break;
            at += size_t(4) * length;
        }
    }
    return count;
}

std::vector<uint8_t> translate(const std::vector<uint8_t>& bytecode) {
    dxvk::DxbcReader reader(reinterpret_cast<const char*>(bytecode.data()), bytecode.size());
    dxvk::DxbcModule module(reader);
    const dxvk::DxbcModuleInfo info{};
    auto shader = module.compile(info, "CS");
    auto& code = shader->code();

    // the descriptor layouts number their bindings in order of declaration
    std::vector<Binding> bindings;
    std::vector<uint32_t> ids;
    for (auto ins : code) {
        if (ins.opCode() == spv::OpDecorate && ins.arg(2) == spv::DecorationBinding) {
            const uint32_t id = ins.arg(1);
            bindings.resize(std::max(bindings.size(), size_t(id + 1)));
            bindings[id] = { ins.arg(3), ins.offset() + 3 };
            ids.push_back(id);
        }
        if (ins.opCode() == spv::OpFunction)
            break;
    }
    for (size_t i = 0; i < ids.size(); i++)
        code.data()[bindings[ids[i]].offset] = static_cast<uint32_t>(i);

    std::vector<uint8_t> spirv(code.size());
    std::copy_n(reinterpret_cast<const uint8_t*>(code.data()), code.size(), spirv.data());
    return spirv;
}

}

std::map<std::string, std::vector<uint8_t>> zlsfg::translateDll(const std::string& path) {
    peparse::parsed_pe* dll = peparse::ParsePEFromFile(path.c_str());
    if (dll == nullptr)
        throw std::runtime_error("not a readable Lossless.dll");
    std::unordered_map<uint32_t, std::vector<uint8_t>> resources;
    peparse::IterRsrc(dll, onResource, &resources);
    peparse::DestructParsedPE(dll);

    std::map<std::string, std::vector<uint8_t>> out;
    for (const auto& [name, id, layout] : table) {
        auto found = resources.find(id);
        if (found == resources.end())
            throw std::runtime_error(std::string("shader not found: ") + name);
        if (declared(found->second) != layout)
            throw std::runtime_error(std::string(name) + " does not fit the graph");
        try {
            out[name] = translate(found->second);
        } catch (const dxvk::DxvkError& e) { // not a std::exception
            throw std::runtime_error(std::string(name) + ": " + e.message());
        }
    }
    return out;
}
